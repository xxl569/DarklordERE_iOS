//! 双大归档 `memmap2` 零拷贝虚拟文件系统（VFS）。
//!
//! - 支持只读直读 `lcsebody1.lst` + `lcsebody1`（3,791 条）与 `soundPackSEVo.lst` + `soundPackSEVo`（10,613 条）
//! - 全部索引采用 ASCII 大写归一化，确保 iOS APFS 区分大小写环境下 100% 大小写无关查找
//! - 根目录外置 BGM（`bgm01.ogg` ~ `bgm12.ogg`）与 `uif_config.json` 同样采用大小写无关扫描匹配

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use encoding_rs::SHIFT_JIS;
use memmap2::Mmap;

use crate::error::{LcseError, LcseResult};

/// `.lst` 索引文件单字节异或密钥。
pub const LST_XOR_KEY_U8: u8 = 0x02;
/// `.lst` 索引文件 32 位异或密钥。
pub const LST_XOR_KEY_U32: u32 = 0x0202_0202;
/// `.lst` 单条目录项固定字节长度。
pub const LST_ENTRY_SIZE: usize = 76;

/// 归档条目资产类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    /// `type = 1`: SNX 脚本或 `NECEMEM`（全文件 XOR `0x03`）。
    Snx = 1,
    /// `type = 3`: 明文 PNG 图像。
    Png = 3,
    /// `type = 4`: 明文 WAV 音效。
    Wav = 4,
    /// `type = 5`: 明文 OGG 语音/环境音。
    Ogg = 5,
    /// 未知/保留类型。
    Unknown = 0,
}

impl EntryType {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Snx,
            3 => Self::Png,
            4 => Self::Wav,
            5 => Self::Ogg,
            _ => Self::Unknown,
        }
    }
}

/// `.lst` 索引解析出的单条元数据。
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// 原始解码名（CP932）。
    pub name: String,
    /// 归一化查询键（大写）。
    pub key: String,
    /// 在数据文件中的字节偏移。
    pub offset: u64,
    /// 在数据文件中的字节长度。
    pub length: usize,
    /// 资源类型。
    pub entry_type: EntryType,
}

/// 单个 `.lst` + 数据包零拷贝映射归档。
pub struct MappedArchive {
    entries: Vec<ArchiveEntry>,
    /// `(类型, 大写键)` -> 条目索引，防止同名不同类型资产碰撞（如 `_CAMSHOTCOUNTDOWN` 同时存在 SNX 与 PNG）。
    typed_index: HashMap<(EntryType, String), usize>,
    /// 无类型回退索引（供仅按文件名查询音效包等场景使用）。
    any_index: HashMap<String, usize>,
    mmap: Mmap,
}

impl MappedArchive {
    /// 解析 `.lst` 并以 `memmap2` 只读映射对应数据包文件。
    pub fn open(lst_path: &Path, pack_path: &Path) -> LcseResult<Self> {
        let lst_bytes = std::fs::read(lst_path)?;
        let entries = parse_lst_bytes(&lst_bytes)?;

        let pack_file = File::open(pack_path)?;
        let pack_len = pack_file.metadata()?.len();
        // SAFETY: 原版游戏数据包在运行期间严格只读，不修改不截断。
        let mmap = unsafe { Mmap::map(&pack_file)? };

        let mut typed_index = HashMap::with_capacity(entries.len() * 2);
        let mut any_index = HashMap::with_capacity(entries.len() * 2);
        for (i, entry) in entries.iter().enumerate() {
            let end = entry
                .offset
                .checked_add(entry.length as u64)
                .ok_or_else(|| LcseError::InvalidArchive {
                    context: "offset overflow",
                    detail: entry.name.clone(),
                })?;
            if end > pack_len {
                return Err(LcseError::InvalidArchive {
                    context: "entry out of pack bounds",
                    detail: format!(
                        "{}: off={} len={} > pack_len={}",
                        entry.name, entry.offset, entry.length, pack_len
                    ),
                });
            }
            typed_index.insert((entry.entry_type, entry.key.clone()), i);
            any_index.entry(entry.key.clone()).or_insert(i);
            // 若文件名含扩展名则同时注册去扩展名键
            if let Some(stem) = strip_extension(&entry.key) {
                typed_index
                    .entry((entry.entry_type, stem.to_string()))
                    .or_insert(i);
                any_index.entry(stem.to_string()).or_insert(i);
            }
        }

        Ok(Self {
            entries,
            typed_index,
            any_index,
            mmap,
        })
    }

    /// 在 Unix/iOS 平台上通知内核释放只读 `mmap` 对应的物理页缓存（`MADV_DONTNEED`），防止 Jetsam 强杀。
    pub fn advise_dontneed(&self) {
        #[cfg(unix)]
        {
            if !self.mmap.is_empty() {
                // SAFETY: `self.mmap` 指针与长度由 `memmap2::Mmap` 保证在生命周期内有效且只读。
                unsafe {
                    let _ = libc::madvise(
                        self.mmap.as_ptr() as *mut libc::c_void,
                        self.mmap.len(),
                        libc::MADV_DONTNEED,
                    );
                }
            }
        }
    }

    /// 归档条目总数。
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空归档。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 遍历全部条目元数据。
    #[inline]
    pub fn entries(&self) -> &[ArchiveEntry] {
        &self.entries
    }

    /// 大小写无关按类型精确查找条目元数据。
    pub fn find_entry_typed(&self, entry_type: EntryType, name: &str) -> Option<&ArchiveEntry> {
        let key = normalize_asset_key(name);
        if let Some(&idx) = self.typed_index.get(&(entry_type, key.clone())) {
            return Some(&self.entries[idx]);
        }
        if let Some(stem) = strip_extension(&key) {
            if let Some(&idx) = self.typed_index.get(&(entry_type, stem.to_string())) {
                return Some(&self.entries[idx]);
            }
        }
        None
    }

    /// 大小写无关查找条目元数据（不限类型）。
    pub fn find_entry(&self, name: &str) -> Option<&ArchiveEntry> {
        let key = normalize_asset_key(name);
        if let Some(&idx) = self.any_index.get(&key) {
            return Some(&self.entries[idx]);
        }
        if let Some(stem) = strip_extension(&key) {
            if let Some(&idx) = self.any_index.get(stem) {
                return Some(&self.entries[idx]);
            }
        }
        None
    }

    /// 零拷贝读取指定条目的原始字节切片。
    #[inline]
    pub fn slice_of(&self, entry: &ArchiveEntry) -> &[u8] {
        let start = entry.offset as usize;
        let end = start + entry.length;
        &self.mmap[start..end]
    }

    /// 大小写无关按类型零拷贝读取原始字节切片。
    pub fn get_bytes_typed(&self, entry_type: EntryType, name: &str) -> Option<&[u8]> {
        let entry = self.find_entry_typed(entry_type, name)?;
        Some(self.slice_of(entry))
    }

    /// 大小写无关按名零拷贝读取原始字节切片及其类型。
    pub fn get_bytes(&self, name: &str) -> Option<(&[u8], EntryType)> {
        let entry = self.find_entry(name)?;
        Some((self.slice_of(entry), entry.entry_type))
    }
}

/// 游戏完整只读 VFS（双大归档 + 根目录外置 BGM 与配置文件）。
pub struct GameVfs {
    root_dir: PathBuf,
    body_pack: MappedArchive,
    sound_pack: MappedArchive,
    /// 根目录文件大小写无关映射（大写文件名 / 去扩展名 -> 真实路径）。
    root_files: HashMap<String, PathBuf>,
}

impl GameVfs {
    /// 打开原版游戏目录（兼容大小写差异的文件名查找）。
    pub fn open(root_dir: impl AsRef<Path>) -> LcseResult<Self> {
        let root_dir = root_dir.as_ref().to_path_buf();
        let mut root_files = HashMap::new();

        for entry in std::fs::read_dir(&root_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                    let upper = fname.to_ascii_uppercase();
                    root_files.insert(upper.clone(), path.clone());
                    if let Some(stem) = strip_extension(&upper) {
                        root_files.entry(stem.to_string()).or_insert(path);
                    }
                }
            }
        }

        let find_req = |logical: &str| -> LcseResult<PathBuf> {
            let key = logical.to_ascii_uppercase();
            root_files
                .get(&key)
                .cloned()
                .ok_or_else(|| LcseError::AssetNotFound(format!("根目录缺少必须文件: {logical}")))
        };

        let body_lst = find_req("lcsebody1.lst")?;
        let body_dat = find_req("lcsebody1")?;
        let sound_lst = find_req("soundPackSEVo.lst")?;
        let sound_dat = find_req("soundPackSEVo")?;

        let body_pack = MappedArchive::open(&body_lst, &body_dat)?;
        let sound_pack = MappedArchive::open(&sound_lst, &sound_dat)?;

        Ok(Self {
            root_dir,
            body_pack,
            sound_pack,
            root_files,
        })
    }

    /// 游戏资产根目录。
    #[inline]
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// `lcsebody1` 主归档引用。
    #[inline]
    pub fn body_pack(&self) -> &MappedArchive {
        &self.body_pack
    }

    /// `soundPackSEVo` 音频归档引用。
    #[inline]
    pub fn sound_pack(&self) -> &MappedArchive {
        &self.sound_pack
    }

    /// 对 2.52 GiB 双归档只读 `mmap` 主动执行 `MADV_DONTNEED` 物理页归还（切后台/低内存告警调用）。
    pub fn advise_dontneed(&self) {
        self.body_pack.advise_dontneed();
        self.sound_pack.advise_dontneed();
    }

    /// 大小写无关获取 SNX/NECEMEM 原始加密字节（仍需 XOR `0x03`），按 `EntryType::Snx` 隔离防同名 PNG 碰撞。
    pub fn get_snx_encrypted(&self, name: &str) -> LcseResult<&[u8]> {
        self.body_pack
            .get_bytes_typed(EntryType::Snx, name)
            .ok_or_else(|| LcseError::AssetNotFound(format!("SNX: {name}")))
    }

    /// 大小写无关获取 PNG 原始字节（明文），按 `EntryType::Png` 隔离防同名 SNX 碰撞。
    pub fn get_png_bytes(&self, name: &str) -> LcseResult<&[u8]> {
        self.body_pack
            .get_bytes_typed(EntryType::Png, name)
            .ok_or_else(|| LcseError::AssetNotFound(format!("PNG: {name}")))
    }

    /// 大小写无关获取封包内音效/语音/BGV 原始字节与类型（WAV 或 OGG）。
    pub fn get_sound_bytes(&self, name: &str) -> LcseResult<(&[u8], EntryType)> {
        self.sound_pack
            .get_bytes(name)
            .ok_or_else(|| LcseError::AssetNotFound(format!("Sound: {name}")))
    }

    /// 大小写无关查找根目录外置 BGM 文件路径（如 `bgm01` 或 `bgm01.ogg`）。
    pub fn find_external_bgm(&self, name: &str) -> Option<&Path> {
        let key = normalize_asset_key(name);
        if let Some(p) = self.root_files.get(&key) {
            return Some(p.as_path());
        }
        let with_ogg = format!("{key}.OGG");
        if let Some(p) = self.root_files.get(&with_ogg) {
            return Some(p.as_path());
        }
        if let Some(stem) = strip_extension(&key) {
            if let Some(p) = self.root_files.get(stem) {
                return Some(p.as_path());
            }
        }
        None
    }

    /// 大小写无关查找根目录任意文件（如 `uif_config.json`、`WenQuanYi_CNJP.ttf`）。
    pub fn find_root_file(&self, name: &str) -> Option<&Path> {
        let key = name.trim().to_ascii_uppercase();
        self.root_files.get(&key).map(PathBuf::as_path)
    }

    /// 枚举 `lcsebody1` 中全部 SNX 条目（不含 `NECEMEM`）。
    pub fn list_snx_names(&self) -> Vec<&str> {
        self.body_pack
            .entries()
            .iter()
            .filter(|e| e.entry_type == EntryType::Snx && e.key != "NECEMEM")
            .map(|e| e.name.as_str())
            .collect()
    }
}

/// 解析 `.lst` 二进制索引表。
pub fn parse_lst_bytes(data: &[u8]) -> LcseResult<Vec<ArchiveEntry>> {
    if data.len() < 4 {
        return Err(LcseError::InvalidArchive {
            context: "lst header",
            detail: format!("文件过短: {} bytes", data.len()),
        });
    }
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) ^ LST_XOR_KEY_U32;
    let expected_len = 4usize
        .checked_add((count as usize).saturating_mul(LST_ENTRY_SIZE))
        .ok_or_else(|| LcseError::InvalidArchive {
            context: "lst count overflow",
            detail: format!("count={count}"),
        })?;
    if data.len() < expected_len {
        return Err(LcseError::InvalidArchive {
            context: "lst truncated",
            detail: format!("count={count}, need {expected_len} bytes, got {}", data.len()),
        });
    }

    let mut entries = Vec::with_capacity(count as usize);
    let mut name_buf = [0u8; 64];
    for i in 0..count as usize {
        let base = 4 + i * LST_ENTRY_SIZE;
        let offset = u32::from_le_bytes([
            data[base],
            data[base + 1],
            data[base + 2],
            data[base + 3],
        ]) ^ LST_XOR_KEY_U32;
        let length = u32::from_le_bytes([
            data[base + 4],
            data[base + 5],
            data[base + 6],
            data[base + 7],
        ]) ^ LST_XOR_KEY_U32;

        // 仅非零字节 XOR 0x02
        let mut name_len = 64usize;
        for j in 0..64 {
            let b = data[base + 8 + j];
            if b == 0 {
                name_len = j;
                break;
            }
            name_buf[j] = b ^ LST_XOR_KEY_U8;
        }
        let (name_cow, _, _) = SHIFT_JIS.decode(&name_buf[..name_len]);
        let name = name_cow.into_owned();
        let key = normalize_asset_key(&name);

        let raw_type = u32::from_le_bytes([
            data[base + 72],
            data[base + 73],
            data[base + 74],
            data[base + 75],
        ]);
        let entry_type = EntryType::from_u32(raw_type);

        entries.push(ArchiveEntry {
            name,
            key,
            offset: offset as u64,
            length: length as usize,
            entry_type,
        });
    }
    Ok(entries)
}

/// 归一化资源名：去除首尾空白、反斜杠统一转正斜杠、去除 `./` 前缀并转为大写。
pub fn normalize_asset_key(name: &str) -> String {
    let trimmed = name.trim().replace('\\', "/");
    let stripped = trimmed
        .strip_prefix("./")
        .unwrap_or(&trimmed)
        .rsplit('/')
        .next()
        .unwrap_or(&trimmed);
    stripped.to_ascii_uppercase()
}

fn strip_extension(s: &str) -> Option<&str> {
    let dot = s.rfind('.')?;
    if dot > 0 {
        Some(&s[..dot])
    } else {
        None
    }
}
