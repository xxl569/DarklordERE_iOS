//! 音频解码、DirectSound 音量/声像换算、7 角色独立语音禁播逻辑与 16 MiB SE LRU 缓存。
//!
//! - 不在 Rust 侧实现软混音器；音频混音交由 Godot `AudioServer` 4 Bus (`BGM`/`Env`/`SE`/`Voice`) 完成
//! - 统一将 WAV（含 PCM 8/16/24/32-bit 与 **32-bit IEEE Float `tag=3`**）规范化为 PCM16 供 `AudioStreamWAV` 使用
//! - SE 音效缓存严格封顶 ≤ 16 MiB；角色语音按需直出并在播完立即释放

use std::sync::Arc;

use crate::error::{LcseError, LcseResult};
use crate::lru::{ByteLruCache, ByteSized, SE_LRU_MAX_BYTES};
use crate::vfs::{normalize_asset_key, EntryType, GameVfs};

/// 静音阈值 dB（对应 DirectSound `-10000` 百分之一分贝 / Godot 静音）。
pub const SILENT_DB: f32 = -80.0;

/// 规范化后的 PCM16 音频数据（可直接喂给 Godot `AudioStreamWAV`）。
#[derive(Debug, Clone)]
pub struct Pcm16Audio {
    pub sample_rate: u32,
    pub channels: u16,
    /// 原始 WAV format tag（`1` = PCM, `3` = IEEE Float）。
    pub source_format_tag: u16,
    /// 交错排列的 16-bit 有符号 PCM 采样点。
    pub samples: Vec<i16>,
}

impl Pcm16Audio {
    /// 导出小端字节序列（`AudioStreamWAV::FORMAT_16_BITS` 所需格式）。
    pub fn to_le_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.samples.len() * 2);
        for &s in &self.samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    /// 音频时长（毫秒）。
    pub fn duration_ms(&self) -> u64 {
        if self.sample_rate == 0 || self.channels == 0 {
            return 0;
        }
        let frames = self.samples.len() as u64 / self.channels as u64;
        frames * 1000 / self.sample_rate as u64
    }
}

impl ByteSized for Pcm16Audio {
    fn byte_size(&self) -> usize {
        self.samples.len() * std::mem::size_of::<i16>()
    }
}

impl ByteSized for Arc<Pcm16Audio> {
    fn byte_size(&self) -> usize {
        self.samples.len() * std::mem::size_of::<i16>()
    }
}

/// 解析明文 WAV 字节流（兼容 PCM 8/16/24/32-bit 与 32-bit/64-bit IEEE Float `tag=3`）并转为 PCM16。
pub fn decode_wav_to_pcm16(raw: &[u8]) -> LcseResult<Pcm16Audio> {
    if raw.len() < 12 || &raw[0..4] != b"RIFF" || &raw[8..12] != b"WAVE" {
        return Err(LcseError::AudioDecode("不是有效的 RIFF/WAVE 头".to_string()));
    }

    let mut fmt_tag: Option<u16> = None;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut data_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= raw.len() {
        let chunk_id = &raw[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            raw[pos + 4],
            raw[pos + 5],
            raw[pos + 6],
            raw[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.saturating_add(chunk_size).min(raw.len());
        let payload = &raw[pos..end];

        if chunk_id == b"fmt " {
            if payload.len() < 16 {
                return Err(LcseError::AudioDecode("WAV fmt 块过短".to_string()));
            }
            let mut tag = u16::from_le_bytes([payload[0], payload[1]]);
            channels = u16::from_le_bytes([payload[2], payload[3]]);
            sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);
            // 兼容 WAVE_FORMAT_EXTENSIBLE (0xFFFE)
            if tag == 0xFFFE && payload.len() >= 26 {
                tag = u16::from_le_bytes([payload[24], payload[25]]);
            }
            fmt_tag = Some(tag);
        } else if chunk_id == b"data" {
            data_slice = Some(payload);
        }

        // RIFF chunk 按偶数字节对齐
        pos = pos.saturating_add(chunk_size + (chunk_size & 1));
    }

    let tag = fmt_tag.ok_or_else(|| LcseError::AudioDecode("WAV 缺少 fmt 块".to_string()))?;
    let data = data_slice.ok_or_else(|| LcseError::AudioDecode("WAV 缺少 data 块".to_string()))?;
    if channels == 0 || sample_rate == 0 {
        return Err(LcseError::AudioDecode(format!(
            "WAV 声道或采样率无效: ch={channels}, sr={sample_rate}"
        )));
    }

    let samples = match (tag, bits_per_sample) {
        // 标准 PCM
        (1, 8) => data.iter().map(|&b| ((b as i16) - 128) << 8).collect(),
        (1, 16) => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect(),
        (1, 24) => data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| {
                let s24 = ((c[2] as i8 as i32) << 16) | ((c[1] as i32) << 8) | (c[0] as i32);
                (s24 >> 8) as i16
            })
            .collect(),
        (1, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                let s32 = i32::from_le_bytes(*c);
                (s32 >> 16) as i16
            })
            .collect(),
        // IEEE Float 32-bit (如原盘 SE044C, tag=3)
        (3, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                let f = f32::from_le_bytes(*c);
                float_sample_to_i16(f)
            })
            .collect(),
        // IEEE Float 64-bit
        (3, 64) => data
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| {
                let f = f64::from_le_bytes(*c) as f32;
                float_sample_to_i16(f)
            })
            .collect(),
        _ => {
            return Err(LcseError::AudioDecode(format!(
                "不支持的 WAV 格式: tag={tag}, bits={bits_per_sample}"
            )));
        }
    };

    Ok(Pcm16Audio {
        sample_rate,
        channels,
        source_format_tag: tag,
        samples,
    })
}

#[inline]
fn float_sample_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32767.0).round() as i16
}

/// 校验明文 OGG 容器头（供 Godot `AudioStreamOggVorbis` 直接流式解码）。
#[inline]
pub fn is_valid_ogg(raw: &[u8]) -> bool {
    raw.len() >= 28 && &raw[0..4] == b"OggS"
}

/// DirectSound 对数音量换算至 Godot `AudioServer` 分贝（dB）：
/// 原引擎公式 (`0x43f890`)：`vol==0 ? -10000 : 2000 * log10(vol / 100.0)`（即 `20 * log10(vol/100)` dB）。
pub fn directsound_vol_to_db(vol_0_100: i32) -> f32 {
    if vol_0_100 <= 0 {
        SILENT_DB
    } else {
        let clamped = vol_0_100.clamp(1, 100) as f32;
        (20.0 * (clamped / 100.0).log10()).max(SILENT_DB)
    }
}

/// 7 角色独立语音音量实时折算（对齐架构红线）：
/// - 若总语音音量 `master_voice_vol <= 0` 或角色独立音量 `char_vol <= 0`，返回 `None`（**0 档直接禁播，不解码不发声**）；
/// - 否则按 `(master * char_vol) / 100` 换算为 dB（当乘积非零但整数除为 0 时至少取 1 防止意外静音）。
pub fn effective_voice_gain_db(master_voice_vol: i32, char_vol: i32) -> Option<f32> {
    if master_voice_vol <= 0 || char_vol <= 0 {
        return None;
    }
    let combined = ((master_voice_vol.clamp(0, 100) * char_vol.clamp(0, 100)) / 100).max(1);
    Some(directsound_vol_to_db(combined))
}

/// 将引擎声像 `Pan` (`[-100..100]`) 映射为立体声平衡 `[-1.0..1.0]`。
#[inline]
pub fn pan_to_balance(pan: i32) -> f32 {
    (pan.clamp(-100, 100) as f32) / 100.0
}

/// 将 LC-ScriptEngine 11 声道映射到 4 条 Godot Bus。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioBus {
    /// 声道 0: 根目录 BGM (`bgm01..12.ogg`)
    Bgm,
    /// 声道 1, 2, 4: SE 音效与系统音效
    Se,
    /// 声道 3: 主角色语音
    Voice,
    /// 声道 5..=10: 6 路 BGV 环境循环音
    Env,
}

impl AudioBus {
    pub fn from_channel(ch: usize) -> Self {
        match ch {
            0 => Self::Bgm,
            1 | 2 | 4 => Self::Se,
            3 => Self::Voice,
            _ => Self::Env,
        }
    }
}

/// 带 16 MiB 硬字节红线的 SE PCM16 LRU 缓存（严禁用于持久化缓存语音）。
pub struct SeAudioCache {
    lru: ByteLruCache<String, Arc<Pcm16Audio>>,
}

impl Default for SeAudioCache {
    fn default() -> Self {
        Self::new(SE_LRU_MAX_BYTES)
    }
}

impl SeAudioCache {
    /// 创建 SE 缓存，自动将上限钳制在 `<= SE_LRU_MAX_BYTES` (16 MiB)。
    pub fn new(max_bytes: usize) -> Self {
        Self {
            lru: ByteLruCache::new(max_bytes.min(SE_LRU_MAX_BYTES)),
        }
    }

    #[inline]
    pub fn current_bytes(&self) -> usize {
        self.lru.current_bytes()
    }

    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.lru.max_bytes()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.lru.clear();
    }

    /// 从 VFS 按需解码 WAV 音效并缓存（自动兼容 PCM 与 IEEE Float `tag=3`）。
    pub fn get_or_load_wav(&mut self, vfs: &GameVfs, name: &str) -> LcseResult<Arc<Pcm16Audio>> {
        let key = normalize_asset_key(name);
        if let Some(hit) = self.lru.get(&key) {
            return Ok(Arc::clone(hit));
        }
        let (bytes, ty) = vfs.get_sound_bytes(name)?;
        if ty != EntryType::Wav {
            return Err(LcseError::AudioDecode(format!(
                "{name}: 期望 WAV(4)，实际 {:?}",
                ty
            )));
        }
        let pcm = Arc::new(decode_wav_to_pcm16(bytes)?);
        self.lru.insert(key, Arc::clone(&pcm));
        Ok(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ieee_float_wav_converts_to_pcm16_cleanly() {
        // 构造一个 32-bit IEEE Float (tag=3), 2ch, 22050Hz 的测试 WAV
        let samples_f32: [f32; 4] = [0.0, 1.0, -1.0, 0.5];
        let data_bytes: Vec<u8> = samples_f32.iter().flat_map(|f| f.to_le_bytes()).collect();

        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let riff_size = (4 + 8 + 16 + 8 + data_bytes.len()) as u32;
        wav.extend_from_slice(&riff_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&3u16.to_le_bytes()); // IEEE Float
        wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&(22050u32 * 8).to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(&32u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data_bytes.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data_bytes);

        let pcm = decode_wav_to_pcm16(&wav).expect("Float WAV 应成功解码");
        assert_eq!(pcm.source_format_tag, 3);
        assert_eq!(pcm.channels, 2);
        assert_eq!(pcm.sample_rate, 22050);
        assert_eq!(pcm.samples, vec![0, 32767, -32767, 16384]);
    }

    #[test]
    fn volume_and_character_mute_rules_match_spec() {
        assert_eq!(directsound_vol_to_db(0), SILENT_DB);
        assert!((directsound_vol_to_db(100) - 0.0).abs() < 1e-4);
        assert!((directsound_vol_to_db(50) - (-6.0206)).abs() < 1e-3);
        assert_eq!(effective_voice_gain_db(100, 0), None);
        assert_eq!(effective_voice_gain_db(0, 100), None);
        assert!(effective_voice_gain_db(100, 100).is_some());
    }
}
