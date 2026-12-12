//! 独立 iOS JSON 全局配置与 9 页×10 槽（90 槽）存档系统。
//!
//! - 完全独立 JSON 存储，严禁读写 PC `.LCS` 文件
//! - 内置可选的 **一键全 CG / 全回想解锁视图开关**：开启后 VM 读取 `COM[95]`、`COM[99..=737]`、`COM[738..=797]`
//!   时动态返回 `1`，绝不覆写破坏玩家原始进度数据，关闭即可还原真实解锁进度

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{LcseError, LcseResult};

/// 存档页数（9 页）。
pub const SAVE_PAGES: usize = 9;
/// 每页存档槽位数（10 槽）。
pub const SLOTS_PER_PAGE: usize = 10;
/// 存档槽位总数（90 槽：`slot_00.json` ~ `slot_89.json`）。
pub const MAX_SAVE_SLOTS: usize = SAVE_PAGES * SLOTS_PER_PAGE;

/// `COM` 中一周目通关 / Extra 解锁索引。
pub const COM_EXTRA_UNLOCK_IDX: usize = 95;
/// `COM` 中 639 张 CG 解锁区起始索引（含）。
pub const COM_CG_UNLOCK_START: usize = 99;
/// `COM` 中 639 张 CG 解锁区结束索引（含）。
pub const COM_CG_UNLOCK_END: usize = 737;
/// `COM` 中 60 个回想场景解锁区起始索引（含）。
pub const COM_RECOLLECTION_UNLOCK_START: usize = 738;
/// `COM` 中 60 个回想场景解锁区结束索引（含）。
pub const COM_RECOLLECTION_UNLOCK_END: usize = 797;

/// iOS 画面显示模式（接管原生设置页「窗口 / 全屏」按钮）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DisplayMode {
    /// 对应 `COM[3] == 0`：4:3 原比例居中（左右黑边放置可折叠快捷栏）。
    #[default]
    Fit4x3Center,
    /// 对应 `COM[3] == 1`：等比放大裁切填满 16:9（ADV 演出态采底对齐防字幕出屏；全屏 UI 态自动回退 4:3）。
    FillCropBottomAligned,
}

impl DisplayMode {
    pub fn from_com3(v: i32) -> Self {
        if v != 0 {
            Self::FillCropBottomAligned
        } else {
            Self::Fit4x3Center
        }
    }

    pub fn to_com3(self) -> i32 {
        match self {
            Self::Fit4x3Center => 0,
            Self::FillCropBottomAligned => 1,
        }
    }
}

/// iOS 端专属配置选项（与原版 `common_int` 正交共存）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IosOptions {
    /// 一键全 CG / 全回想解锁视图开关（不破坏底层 `common_int` 真实进度）。
    pub unlock_all_cg_and_recollection: bool,
    /// 当前接管后的显示模式（与 `COM[3]` 双向同步）。
    pub display_mode: DisplayMode,
    /// 是否屏蔽 PC 启动时的「是否以全屏模式启动？」询问弹窗（iOS 默认 `true`）。
    pub suppress_startup_fullscreen_prompt: bool,
    /// 是否将「结束游戏 (`HALT`)」接管为安全「返回标题」（iOS 默认 `true`）。
    pub exit_redirects_to_title: bool,
    /// 16:9 左右黑边快捷栏折叠状态（持久化供 UI 层恢复）。
    pub sidebar_collapsed: bool,
}

impl Default for IosOptions {
    fn default() -> Self {
        Self {
            unlock_all_cg_and_recollection: false,
            display_mode: DisplayMode::Fit4x3Center,
            suppress_startup_fullscreen_prompt: true,
            exit_redirects_to_title: true,
            sidebar_collapsed: false,
        }
    }
}

/// 独立 JSON 全局配置与已读/解锁数据（替代 PC 端 `SAVE__.LCS`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSaveData {
    pub schema_version: u32,
    /// 持久化全局整数（798 项，保存真实进度，不受全解锁视图开关污染）。
    pub common_int: Vec<i32>,
    /// 30,801 句全局已读位图的稀疏已读索引集合（有序去重，极大缩小 JSON 体积）。
    pub read_message_indices: Vec<u32>,
    /// 已读位图总容量（本作 30,801）。
    pub common_bool_len: usize,
    /// iOS 专属扩展选项。
    pub ios_options: IosOptions,
}

impl GlobalSaveData {
    pub fn new(n_common_int: usize, n_common_bool: usize) -> Self {
        Self {
            schema_version: 1,
            common_int: vec![0; n_common_int],
            read_message_indices: Vec::new(),
            common_bool_len: n_common_bool,
            ios_options: IosOptions::default(),
        }
    }

    /// 将稀疏已读列表还原为完整 `Vec<bool>` 位图。
    pub fn expand_common_bool(&self, target_len: usize) -> Vec<bool> {
        let mut bits = vec![false; target_len];
        for &idx in &self.read_message_indices {
            if let Some(slot) = bits.get_mut(idx as usize) {
                *slot = true;
            }
        }
        bits
    }

    /// 从完整 `common_bool` 位图编码为稀疏已读列表。
    pub fn pack_common_bool(&mut self, bits: &[bool]) {
        self.common_bool_len = bits.len();
        self.read_message_indices.clear();
        for (i, &read) in bits.iter().enumerate() {
            if read {
                self.read_message_indices.push(i as u32);
            }
        }
    }

    /// 判定给定 `common_int` 下标是否属于全 CG/全回想解锁视图覆盖范围。
    #[inline]
    pub fn is_unlock_view_index(idx: usize) -> bool {
        idx == COM_EXTRA_UNLOCK_IDX
            || (COM_CG_UNLOCK_START..=COM_CG_UNLOCK_END).contains(&idx)
            || (COM_RECOLLECTION_UNLOCK_START..=COM_RECOLLECTION_UNLOCK_END).contains(&idx)
    }
}

/// VM 调用栈单帧快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallFrameSnapshot {
    pub script_name: String,
    pub return_pc: usize,
}

/// 单图层状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LayerSnapshot {
    pub image_name: Option<String>,
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub src_x: i32,
    pub src_y: i32,
    pub src_w: i32,
    pub src_h: i32,
    pub mask_slot: i32,
    pub hide_with_msg: bool,
}

/// 单遮罩槽快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MaskSlotSnapshot {
    pub image_name: Option<String>,
}

/// 单声道播放快照（用于读档后恢复 BGM 与 6 路循环 BGV）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AudioChannelSnapshot {
    pub sound_name: Option<String>,
    pub looping: bool,
    pub playing: bool,
    pub external_stream: bool,
    pub pack_id: i32,
}

/// 单个常驻 HUD 系统按钮的可见/使能快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SysButtonSnapshot {
    pub visible: bool,
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// 单个剧情存档槽的完整 JSON 快照（对应 9 页 × 10 槽 = 90 槽）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlotData {
    pub schema_version: u32,
    pub slot_index: usize,
    /// 存档时间展示字符串（如 `"12/12 04:00"`）。
    pub timestamp: String,
    /// 当前对白摘要（简体中文纯文本，供 9 页槽位列表显示）。
    pub summary_text: String,
    /// 当前执行脚本名。
    pub script_name: String,
    /// 恢复执行的指令 PC。
    pub pc: usize,
    /// 完整子脚本调用栈（保证子脚本内任意句存读档精确返回父脚本）。
    pub call_stack: Vec<CallFrameSnapshot>,
    /// 局部整数池 (`scope 0`, 389 项)。
    pub vars_int: Vec<i32>,
    /// 局部布尔池 (`scope 2`, 46 项)。
    pub vars_bool: Vec<bool>,
    /// 局部字符串池 (`scope 4`, 27 项，保留原始 CP932 字节以无损兼容内部文件名/拼接)。
    pub vars_str_raw: Vec<Vec<u8>>,
    /// 主舞台图层快照。
    pub main_layers: Vec<LayerSnapshot>,
    /// 主舞台遮罩槽快照。
    pub main_masks: Vec<MaskSlotSnapshot>,
    /// 11 声道音频播放状态快照。
    pub audio_channels: Vec<AudioChannelSnapshot>,
    /// 最近一句台词原文（含控制码）与关联语音名（用于读档后重显当前句与语音重播）。
    pub last_message_win: usize,
    pub last_message_text: String,
    pub last_voice_name: Option<String>,
    pub last_voice_char_com_idx: Option<usize>,
    /// 可选的 120×90 缩略图 PNG（Base64 编码，供 UI 层展示）。
    pub thumb_png_base64: Option<String>,
    /// 常驻 HUD 系统按钮的可见/使能状态（向后兼容旧存档 JSON）。
    #[serde(default)]
    pub sys_buttons_state: Vec<SysButtonSnapshot>,
    /// 右键菜单是否允许触发（向后兼容旧存档 JSON，缺省回退为 true）。
    #[serde(default = "default_true")]
    pub rclick_enabled: bool,
}

/// 槽位轻量摘要（用于 9 页存读档界面快速枚举）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlotSummary {
    pub slot_index: usize,
    pub exists: bool,
    pub timestamp: String,
    pub summary_text: String,
}

/// 独立 JSON 存档目录管理器（支持原子写盘与内存/磁盘双模式）。
#[derive(Debug, Clone)]
pub struct JsonSaveStore {
    save_dir: PathBuf,
}

impl JsonSaveStore {
    /// 打开或创建独立 JSON 存档目录（如 iOS `user://saves`）。
    pub fn new(save_dir: impl AsRef<Path>) -> Self {
        Self {
            save_dir: save_dir.as_ref().to_path_buf(),
        }
    }

    #[inline]
    pub fn save_dir(&self) -> &Path {
        &self.save_dir
    }

    pub fn global_config_path(&self) -> PathBuf {
        self.save_dir.join("global_config.json")
    }

    pub fn slot_path(&self, slot_index: usize) -> LcseResult<PathBuf> {
        if slot_index >= MAX_SAVE_SLOTS {
            return Err(LcseError::SaveError(format!(
                "存档槽越界: {slot_index} >= {MAX_SAVE_SLOTS}"
            )));
        }
        Ok(self.save_dir.join(format!("slot_{slot_index:02}.json")))
    }

    /// 读取全局 JSON 配置；若首次启动尚不存在则返回 `Ok(None)`。
    pub fn load_global(&self) -> LcseResult<Option<GlobalSaveData>> {
        let path = self.global_config_path();
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)?;
        let data: GlobalSaveData = serde_json::from_str(&raw)?;
        Ok(Some(data))
    }

    /// 原子写入全局 JSON 配置。
    pub fn save_global(&self, data: &GlobalSaveData) -> LcseResult<()> {
        let path = self.global_config_path();
        let json = serde_json::to_string_pretty(data)?;
        atomic_write_string(&path, &json)
    }

    /// 检查指定槽位是否存在存档。
    pub fn slot_exists(&self, slot_index: usize) -> bool {
        self.slot_path(slot_index).is_ok_and(|p| p.exists())
    }

    /// 读取指定槽位存档。
    pub fn load_slot(&self, slot_index: usize) -> LcseResult<SaveSlotData> {
        let path = self.slot_path(slot_index)?;
        if !path.exists() {
            return Err(LcseError::SaveError(format!("槽位 {slot_index} 无存档")));
        }
        let raw = std::fs::read_to_string(&path)?;
        let data: SaveSlotData = serde_json::from_str(&raw)?;
        Ok(data)
    }

    /// 原子写入指定槽位存档。
    pub fn save_slot(&self, data: &SaveSlotData) -> LcseResult<()> {
        let path = self.slot_path(data.slot_index)?;
        let json = serde_json::to_string_pretty(data)?;
        atomic_write_string(&path, &json)
    }

    /// 删除指定槽位存档。
    pub fn delete_slot(&self, slot_index: usize) -> LcseResult<()> {
        let path = self.slot_path(slot_index)?;
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    /// 获取指定页（`page` ∈ `0..9`）的 10 个槽位摘要。
    pub fn list_page_summaries(&self, page: usize) -> Vec<SaveSlotSummary> {
        let clamped_page = page.min(SAVE_PAGES - 1);
        let base = clamped_page * SLOTS_PER_PAGE;
        (0..SLOTS_PER_PAGE)
            .map(|offset| {
                let idx = base + offset;
                match self.load_slot(idx) {
                    Ok(slot) => SaveSlotSummary {
                        slot_index: idx,
                        exists: true,
                        timestamp: slot.timestamp,
                        summary_text: slot.summary_text,
                    },
                    Err(_) => SaveSlotSummary {
                        slot_index: idx,
                        exists: false,
                        timestamp: String::new(),
                        summary_text: String::new(),
                    },
                }
            })
            .collect()
    }
}

fn atomic_write_string(target: &Path, content: &str) -> LcseResult<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("json.tmp");
    std::fs::write(&tmp, content.as_bytes())?;
    // Windows 下 rename 不能直接覆盖已有文件，需兼容覆盖语义
    if target.exists() {
        let _ = std::fs::remove_file(target);
    }
    std::fs::rename(&tmp, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_and_9page_slot_json_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "lcse_save_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = JsonSaveStore::new(&dir);

        let mut global = GlobalSaveData::new(798, 30801);
        global.common_int[3] = 1;
        global.common_int[99] = 1;
        global.ios_options.unlock_all_cg_and_recollection = true;
        global.ios_options.display_mode = DisplayMode::FillCropBottomAligned;
        let mut bits = vec![false; 30801];
        bits[0] = true;
        bits[12345] = true;
        bits[30800] = true;
        global.pack_common_bool(&bits);

        store.save_global(&global).expect("保存全局 JSON 失败");
        let loaded_global = store.load_global().unwrap().unwrap();
        assert_eq!(loaded_global, global);
        let restored_bits = loaded_global.expand_common_bool(30801);
        assert!(restored_bits[0] && restored_bits[12345] && restored_bits[30800]);
        assert!(!restored_bits[1]);

        // 测试第 9 页最后一槽（slot 89）
        let slot89 = SaveSlotData {
            schema_version: 1,
            slot_index: 89,
            timestamp: "12/12 04:05".to_string(),
            summary_text: "测试对白摘要".to_string(),
            script_name: "s1_puro_00".to_string(),
            pc: 42,
            call_stack: vec![CallFrameSnapshot {
                script_name: "__MainStream".to_string(),
                return_pc: 57,
            }],
            vars_int: vec![7; 389],
            vars_bool: vec![false; 46],
            vars_str_raw: vec![b"ev101a".to_vec()],
            main_layers: vec![],
            main_masks: vec![],
            audio_channels: vec![],
            last_message_win: 1,
            last_message_text: "测试对白".to_string(),
            last_voice_name: Some("SOGINA_0001".to_string()),
            last_voice_char_com_idx: Some(26),
            thumb_png_base64: None,
            sys_buttons_state: vec![SysButtonSnapshot {
                visible: true,
                enabled: true,
            }],
            rclick_enabled: true,
        };
        store.save_slot(&slot89).expect("保存槽 89 失败");
        let loaded_slot = store.load_slot(89).expect("读取槽 89 失败");
        assert_eq!(loaded_slot, slot89);

        // 验证旧版 JSON（缺少 sys_buttons_state / rclick_enabled）向后兼容反序列化
        let mut legacy_val: serde_json::Value =
            serde_json::to_value(&slot89).expect("序列化旧格式样本失败");
        let obj = legacy_val.as_object_mut().unwrap();
        obj.remove("sys_buttons_state");
        obj.remove("rclick_enabled");
        let legacy_loaded: SaveSlotData =
            serde_json::from_value(legacy_val).expect("旧版存档 JSON 向后兼容反序列化失败");
        assert!(legacy_loaded.sys_buttons_state.is_empty());
        assert!(legacy_loaded.rclick_enabled);

        let page8 = store.list_page_summaries(8);
        assert_eq!(page8.len(), 10);
        assert!(page8[9].exists);
        assert_eq!(page8[9].slot_index, 89);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
