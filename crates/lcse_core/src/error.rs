//! 核心错误类型定义。

use thiserror::Error;

/// `lcse_core` 统一错误枚举。
#[derive(Debug, Error)]
pub enum LcseError {
    #[error("I/O 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON 序列化/反序列化错误: {0}")]
    Json(#[from] serde_json::Error),

    #[error("归档索引或封包格式无效 ({context}): {detail}")]
    InvalidArchive { context: &'static str, detail: String },

    #[error("资源未找到: {0}")]
    AssetNotFound(String),

    #[error("SNX/NECEMEM 脚本格式无效 ({name}): {detail}")]
    InvalidScript { name: String, detail: String },

    #[error("未知 VM Opcode: 0x{opcode:02X} (脚本 {script}, pc={pc})")]
    UnknownOpcode {
        script: String,
        pc: usize,
        opcode: u32,
    },

    #[error("未知 Syscall ID: {id} (脚本 {script}, pc={pc})")]
    UnknownSyscall {
        script: String,
        pc: usize,
        id: u32,
    },

    #[error("VM 运行时错误 ({script}@{pc}): {detail}")]
    VmRuntime {
        script: String,
        pc: usize,
        detail: String,
    },

    #[error("PNG 解码错误: {0}")]
    ImageDecode(String),

    #[error("音频解码错误: {0}")]
    AudioDecode(String),

    #[error("存档读写错误: {0}")]
    SaveError(String),
}

pub type LcseResult<T> = Result<T, LcseError>;
