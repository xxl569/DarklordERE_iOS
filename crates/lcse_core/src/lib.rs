//! `lcse_core` — ダークロード ERE (LC-ScriptEngine ver.1.661) 纯 Rust 确定性核心引擎。
//!
//! 严格零 Godot 依赖，涵盖：
//! - 双归档 `memmap2` 零拷贝 VFS（大小写无关索引）
//! - `NECEMEM` 与 SNX 字节码解析及全量静态覆盖审计
//! - CP932 + 975 外字→简体中文替换、变量内插 (`\x04`/`\x05`/`\x06`) 与消息控制码 (`\x01`/`\x02`/`\x03`)
//! - 20+2 Opcode + 全部 106 Syscall 确定性协程 VM（双舞台上下文、弹窗屏蔽、窗口/全屏与退出接管）
//! - RGB+Mask 预合成、超大纹理 (`552×8434`) ≤2048px 安全切片与 128 MiB 纹理 LRU
//! - IEEE Float WAV (`tag=3`) 转 PCM16、DirectSound 音量/7 角色禁播折算与 16 MiB SE LRU
//! - 独立 JSON 全局配置、9 页存读档与一键全 CG/回想解锁视图开关

pub mod audio;
pub mod error;
pub mod image;
pub mod lru;
pub mod save;
pub mod snx;
pub mod stage;
pub mod text;
pub mod vfs;
pub mod vm;

pub use audio::{
    decode_wav_to_pcm16, directsound_vol_to_db, effective_voice_gain_db, is_valid_ogg,
    pan_to_balance, AudioBus, Pcm16Audio, SeAudioCache, SILENT_DB,
};
pub use error::{LcseError, LcseResult};
pub use image::{
    compose_rgb_with_mask, crop_sub_image, decode_png_rgba, slice_image_safe, ImageTile,
    RgbaImage, TextureCache, TextureKey, MAX_TEXTURE_TILE_DIM,
};
pub use lru::{ByteLruCache, ByteSized, SE_LRU_MAX_BYTES, TEXTURE_LRU_MAX_BYTES};
pub use save::{
    DisplayMode, GlobalSaveData, IosOptions, JsonSaveStore, SaveSlotData, SaveSlotSummary,
    SysButtonSnapshot, MAX_SAVE_SLOTS, SAVE_PAGES, SLOTS_PER_PAGE,
};
pub use snx::{Necemem, Opcode, SnxAuditReport, SnxInstruction, SnxScript, SyscallId};
pub use stage::{
    AudioChannelState, BacklogEntry, BacklogState, ClickableItem, ClickableMap, DirtyFlags,
    GraphicEffectKind, LayerState, MaskSlotState, MsgWindowState, SaveLoadItem, SaveLoadMap,
    StageContext, StageState, SysButtonState, VmEvent, LOGICAL_HEIGHT, LOGICAL_WIDTH,
};
pub use text::{
    EmptyVarLookup, MessageToken, TextDecoder, VarLookup, DEFAULT_UIF_SOURCE_CHARS,
    DEFAULT_UIF_TARGET_CHARS,
};
pub use vfs::{
    normalize_asset_key, parse_lst_bytes, ArchiveEntry, EntryType, GameVfs, MappedArchive,
};
pub use vm::{LcseVm, PendingMapWait, PendingMessage, PendingMsgBox, StackValue, VmMemory, VmYield};

/// 对整个原盘 `GameVfs` 中的全部 269 条 SNX 执行静态字节码与 Syscall 全覆盖审计。
pub fn audit_all_snx(vfs: &GameVfs) -> LcseResult<SnxAuditReport> {
    let mut total = SnxAuditReport::default();
    for name in vfs.list_snx_names() {
        let enc = vfs.get_snx_encrypted(name)?;
        let script = SnxScript::parse_encrypted(name, enc)?;
        let report = script.validate_instructions()?;
        total.merge(report);
    }
    Ok(total)
}
