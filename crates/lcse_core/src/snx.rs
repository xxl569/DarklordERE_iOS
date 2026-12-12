//! `NECEMEM` 常量预载表与 SNX 字节码解析器，以及 20 Opcode + 106 Syscall 精确规格枚举。

use crate::error::{LcseError, LcseResult};

/// SNX / `NECEMEM` 全文件单字节 XOR 密钥。
pub const SNX_XOR_KEY: u8 = 0x03;

/// `NECEMEM` (`NECEMEM.SNI`) 解析结果（对应 `0x46b7e0`）。
#[derive(Debug, Clone)]
pub struct Necemem {
    pub n_int: usize,
    pub n_bool: usize,
    pub n_str: usize,
    pub n_const_int: usize,
    pub n_const_bool: usize,
    pub n_const_str: usize,
    pub n_common_int: usize,
    pub n_common_bool: usize,
    pub const_int: Vec<i32>,
    pub const_bool: Vec<bool>,
    /// 原始 CP932 字节串（不含尾部 `\0`）。
    pub const_str: Vec<Vec<u8>>,
}

impl Necemem {
    /// 从 `lcsebody1` 中的原始加密字节（XOR `0x03`）解析 `NECEMEM`。
    pub fn parse_encrypted(encrypted: &[u8]) -> LcseResult<Self> {
        let dec: Vec<u8> = encrypted.iter().map(|&b| b ^ SNX_XOR_KEY).collect();
        Self::parse_decrypted(&dec)
    }

    /// 从已解密字节流解析 `NECEMEM`。
    pub fn parse_decrypted(dec: &[u8]) -> LcseResult<Self> {
        if dec.len() < 32 {
            return Err(LcseError::InvalidScript {
                name: "NECEMEM".to_string(),
                detail: format!("头部长度不足 32B: {}", dec.len()),
            });
        }
        let read_u32 = |off: usize| -> u32 {
            u32::from_le_bytes([dec[off], dec[off + 1], dec[off + 2], dec[off + 3]])
        };
        let n_int = read_u32(0) as usize;
        let n_bool = read_u32(4) as usize;
        let n_str = read_u32(8) as usize;
        let n_const_int = read_u32(12) as usize;
        let n_const_bool = read_u32(16) as usize;
        let n_const_str = read_u32(20) as usize;
        let n_common_int = read_u32(24) as usize;
        let n_common_bool = read_u32(28) as usize;

        let mut pos = 32usize;
        let cint_bytes = n_const_int.saturating_mul(4);
        if pos + cint_bytes + n_const_bool > dec.len() {
            return Err(LcseError::InvalidScript {
                name: "NECEMEM".to_string(),
                detail: "常量池超出文件边界".to_string(),
            });
        }

        let mut const_int = Vec::with_capacity(n_const_int);
        for _ in 0..n_const_int {
            let v = i32::from_le_bytes([dec[pos], dec[pos + 1], dec[pos + 2], dec[pos + 3]]);
            const_int.push(v);
            pos += 4;
        }

        let mut const_bool = Vec::with_capacity(n_const_bool);
        for _ in 0..n_const_bool {
            const_bool.push(dec[pos] != 0);
            pos += 1;
        }

        let mut const_str = Vec::with_capacity(n_const_str);
        for idx in 0..n_const_str {
            if pos + 4 > dec.len() {
                return Err(LcseError::InvalidScript {
                    name: "NECEMEM".to_string(),
                    detail: format!("const_str[{idx}] 长度头越界"),
                });
            }
            let slen = read_u32(pos) as usize;
            pos += 4;
            if pos + slen > dec.len() {
                return Err(LcseError::InvalidScript {
                    name: "NECEMEM".to_string(),
                    detail: format!("const_str[{idx}] 负载越界 (len={slen})"),
                });
            }
            let mut raw = dec[pos..pos + slen].to_vec();
            while raw.last() == Some(&0) {
                raw.pop();
            }
            const_str.push(raw);
            pos += slen;
        }

        Ok(Self {
            n_int,
            n_bool,
            n_str,
            n_const_int,
            n_const_bool,
            n_const_str,
            n_common_int,
            n_common_bool,
            const_int,
            const_bool,
            const_str,
        })
    }
}

/// 全部 VM Opcode 枚举（跳表 `0x46b6c0`，本作使用 20 个，另完整保留 `DIV`/`MOD`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Opcode {
    Halt = 0x00,
    Add = 0x01,
    Sub = 0x02,
    Mul = 0x03,
    Div = 0x04,
    Mod = 0x05,
    Neg = 0x06,
    Cmp = 0x07,
    Jmp = 0x08,
    Jnz = 0x09,
    Jz = 0x0A,
    Assign = 0x0B,
    Pop = 0x0C,
    Syscall = 0x0D,
    Return = 0x0E,
    PushVar = 0x0F,
    PushRef = 0x10,
    PushImm = 0x11,
    Inc = 0x12,
    Dec = 0x13,
    Nop = 0x14,
    Line = 0x15,
}

impl Opcode {
    pub fn from_u32(op: u32) -> Option<Self> {
        match op {
            0x00 => Some(Self::Halt),
            0x01 => Some(Self::Add),
            0x02 => Some(Self::Sub),
            0x03 => Some(Self::Mul),
            0x04 => Some(Self::Div),
            0x05 => Some(Self::Mod),
            0x06 => Some(Self::Neg),
            0x07 => Some(Self::Cmp),
            0x08 => Some(Self::Jmp),
            0x09 => Some(Self::Jnz),
            0x0A => Some(Self::Jz),
            0x0B => Some(Self::Assign),
            0x0C => Some(Self::Pop),
            0x0D => Some(Self::Syscall),
            0x0E => Some(Self::Return),
            0x0F => Some(Self::PushVar),
            0x10 => Some(Self::PushRef),
            0x11 => Some(Self::PushImm),
            0x12 => Some(Self::Inc),
            0x13 => Some(Self::Dec),
            0x14 => Some(Self::Nop),
            0x15 => Some(Self::Line),
            _ => None,
        }
    }
}

/// 全部 106 个已实证 Syscall ID（分发表基址 `0x4cd098`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum SyscallId {
    // 流程控制、系统初始化与计时 (10)
    LoadSnx = 10,
    CallSnx = 11,
    SetWindowTitle = 12,
    ResetTimer = 13,
    WaitTimer = 14,
    WaitClickOrTime = 15,
    // 图层、RGB+Mask 合成与转场特效 (13)
    AllocLayers = 16,
    AllocLayerMasks = 17,
    LoadLayer = 18,
    LoadLayerMask = 19,
    SetLayerVisible = 20,
    SetLayerPos = 21,
    SetLayerSrcRect = 22,
    BindLayerMask = 23,
    GraphicEffect = 26,
    SetDefaultEffectSpeed = 27,
    // 消息窗口与文本渲染 (17)
    AllocMsgWindows = 29,
    SetMsgFont = 30,
    SetMsgFontStyle = 31,
    SetMsgShadow = 32,
    SetMsgOutline = 33,
    SetMsgAntiAlias = 34,
    SetMsgColor = 35,
    SetMsgShadowColor = 36,
    SetMsgShadowOffset = 37,
    SetMsgRect = 38,
    SetMsgLineSpace = 39,
    SetMsgWordWrap = 40,
    SetMsgKinsoku = 41,
    SetMsgLogEnable = 42,
    SetMsgSpeed = 43,
    DrawMessage = 44,
    // 音频系统 (12)
    AllocAudioChannels = 45,
    BindAudioPack = 46,
    SetAudioStreamMode = 47,
    PlaySound = 48,
    AllocSoundPacks = 49,
    MountSoundPack = 50,
    StopSound = 51,
    BindMsgVoiceChannel = 52,
    // 系统按钮、热区、Backlog、RClick、配置与存读档
    AllocSysBtns = 54,
    SetSysBtnLayer = 55,
    SetSysBtnVisible = 56,
    SetSysBtnEnable = 57,
    DefineSysBtn = 58,
    SetSysBtnSound = 59,
    HideMessageBoxMode = 60,
    SetLayerHideWithMsg = 61,
    BindScreenModeVar = 62,
    BindEffectEnableVar = 63,
    BindInstantMsgVar = 64,
    BindChannelVolVar = 65,
    ApplyScreenMode = 66,
    ApplyChannelVolume = 67,
    CreateClickableMap = 68,
    ClearClickableMap = 69,
    WaitClickableMap = 70,
    SetClickableMapItem = 71,
    SetRClickEnable = 73,
    BindSkipModeVar = 74,
    SetMsgCharSpace = 75,
    ToggleSkipMode = 76,
    MsgBox = 77,
    InitBacklog = 80,
    SetBacklogVoiceIcon = 81,
    RunBacklogModal = 82,
    BacklogScrollUp = 83,
    BacklogScrollDown = 84,
    LeaveRClickMenu = 85,
    SetBacklogScrollWrap = 86,
    SetSysBtnEraseId = 87,
    SetSysBtnBacklogId = 88,
    SetSpecialFlag = 89,
    InitSaveSystem = 91,
    ReturnToTitleCleanup = 92,
    SetSaveThumbSize = 94,
    SaveGame = 95,
    LoadGame = 96,
    CreateSaveLoadMap = 97,
    ClearSaveLoadMap = 98,
    WaitSaveLoadMap = 99,
    RefreshSaveSlotUi = 100,
    EnterRClickMenu = 102,
    BindRClickConfigVar = 103,
    GetRand = 104,
    ReplayVoice = 112,
    OpenExternal = 113,
    SaveCommonData = 114,
    StrSub = 115,
    StrCat = 116,
    BindAutoSpeedVar = 119,
    ToggleAutoMode = 121,
    IntToStr = 123,
    FadeOutSound = 125,
    InitInput = 126,
    SetBacklogVisible = 128,
    ClearBacklog = 129,
    BindChannelPanVar = 131,
    ApplyChannelPan = 132,
    ReloadLayerMask = 135,
    SetSaveThumbMode = 136,
    PopCallStack = 138,
    BindVoiceStopVar = 140,
    BindCutInVar = 143,
    ShowCutIn = 144,
    BindExtraFlagVar = 145,
}

impl SyscallId {
    /// 全部 106 个已实证 Syscall 的严格映射。
    pub fn from_u32(id: u32) -> Option<Self> {
        match id {
            10 => Some(Self::LoadSnx),
            11 => Some(Self::CallSnx),
            12 => Some(Self::SetWindowTitle),
            13 => Some(Self::ResetTimer),
            14 => Some(Self::WaitTimer),
            15 => Some(Self::WaitClickOrTime),
            16 => Some(Self::AllocLayers),
            17 => Some(Self::AllocLayerMasks),
            18 => Some(Self::LoadLayer),
            19 => Some(Self::LoadLayerMask),
            20 => Some(Self::SetLayerVisible),
            21 => Some(Self::SetLayerPos),
            22 => Some(Self::SetLayerSrcRect),
            23 => Some(Self::BindLayerMask),
            26 => Some(Self::GraphicEffect),
            27 => Some(Self::SetDefaultEffectSpeed),
            29 => Some(Self::AllocMsgWindows),
            30 => Some(Self::SetMsgFont),
            31 => Some(Self::SetMsgFontStyle),
            32 => Some(Self::SetMsgShadow),
            33 => Some(Self::SetMsgOutline),
            34 => Some(Self::SetMsgAntiAlias),
            35 => Some(Self::SetMsgColor),
            36 => Some(Self::SetMsgShadowColor),
            37 => Some(Self::SetMsgShadowOffset),
            38 => Some(Self::SetMsgRect),
            39 => Some(Self::SetMsgLineSpace),
            40 => Some(Self::SetMsgWordWrap),
            41 => Some(Self::SetMsgKinsoku),
            42 => Some(Self::SetMsgLogEnable),
            43 => Some(Self::SetMsgSpeed),
            44 => Some(Self::DrawMessage),
            45 => Some(Self::AllocAudioChannels),
            46 => Some(Self::BindAudioPack),
            47 => Some(Self::SetAudioStreamMode),
            48 => Some(Self::PlaySound),
            49 => Some(Self::AllocSoundPacks),
            50 => Some(Self::MountSoundPack),
            51 => Some(Self::StopSound),
            52 => Some(Self::BindMsgVoiceChannel),
            54 => Some(Self::AllocSysBtns),
            55 => Some(Self::SetSysBtnLayer),
            56 => Some(Self::SetSysBtnVisible),
            57 => Some(Self::SetSysBtnEnable),
            58 => Some(Self::DefineSysBtn),
            59 => Some(Self::SetSysBtnSound),
            60 => Some(Self::HideMessageBoxMode),
            61 => Some(Self::SetLayerHideWithMsg),
            62 => Some(Self::BindScreenModeVar),
            63 => Some(Self::BindEffectEnableVar),
            64 => Some(Self::BindInstantMsgVar),
            65 => Some(Self::BindChannelVolVar),
            66 => Some(Self::ApplyScreenMode),
            67 => Some(Self::ApplyChannelVolume),
            68 => Some(Self::CreateClickableMap),
            69 => Some(Self::ClearClickableMap),
            70 => Some(Self::WaitClickableMap),
            71 => Some(Self::SetClickableMapItem),
            73 => Some(Self::SetRClickEnable),
            74 => Some(Self::BindSkipModeVar),
            75 => Some(Self::SetMsgCharSpace),
            76 => Some(Self::ToggleSkipMode),
            77 => Some(Self::MsgBox),
            80 => Some(Self::InitBacklog),
            81 => Some(Self::SetBacklogVoiceIcon),
            82 => Some(Self::RunBacklogModal),
            83 => Some(Self::BacklogScrollUp),
            84 => Some(Self::BacklogScrollDown),
            85 => Some(Self::LeaveRClickMenu),
            86 => Some(Self::SetBacklogScrollWrap),
            87 => Some(Self::SetSysBtnEraseId),
            88 => Some(Self::SetSysBtnBacklogId),
            89 => Some(Self::SetSpecialFlag),
            91 => Some(Self::InitSaveSystem),
            92 => Some(Self::ReturnToTitleCleanup),
            94 => Some(Self::SetSaveThumbSize),
            95 => Some(Self::SaveGame),
            96 => Some(Self::LoadGame),
            97 => Some(Self::CreateSaveLoadMap),
            98 => Some(Self::ClearSaveLoadMap),
            99 => Some(Self::WaitSaveLoadMap),
            100 => Some(Self::RefreshSaveSlotUi),
            102 => Some(Self::EnterRClickMenu),
            103 => Some(Self::BindRClickConfigVar),
            104 => Some(Self::GetRand),
            112 => Some(Self::ReplayVoice),
            113 => Some(Self::OpenExternal),
            114 => Some(Self::SaveCommonData),
            115 => Some(Self::StrSub),
            116 => Some(Self::StrCat),
            119 => Some(Self::BindAutoSpeedVar),
            121 => Some(Self::ToggleAutoMode),
            123 => Some(Self::IntToStr),
            125 => Some(Self::FadeOutSound),
            126 => Some(Self::InitInput),
            128 => Some(Self::SetBacklogVisible),
            129 => Some(Self::ClearBacklog),
            131 => Some(Self::BindChannelPanVar),
            132 => Some(Self::ApplyChannelPan),
            135 => Some(Self::ReloadLayerMask),
            136 => Some(Self::SetSaveThumbMode),
            138 => Some(Self::PopCallStack),
            140 => Some(Self::BindVoiceStopVar),
            143 => Some(Self::BindCutInVar),
            144 => Some(Self::ShowCutIn),
            145 => Some(Self::BindExtraFlagVar),
            _ => None,
        }
    }
}

/// 单条固定 12B SNX 字节码指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnxInstruction {
    pub op: u32,
    pub a1: u32,
    pub a2: u32,
}

/// 解析完成的单个 SNX 脚本。
#[derive(Debug, Clone)]
pub struct SnxScript {
    pub name: String,
    pub instructions: Vec<SnxInstruction>,
    pub string_pool: Vec<u8>,
}

impl SnxScript {
    /// 从原始 XOR `0x03` 加密字节解析 SNX 脚本。
    pub fn parse_encrypted(name: impl Into<String>, encrypted: &[u8]) -> LcseResult<Self> {
        let dec: Vec<u8> = encrypted.iter().map(|&b| b ^ SNX_XOR_KEY).collect();
        Self::parse_decrypted(name, &dec)
    }

    /// 从已解密字节解析 SNX 脚本并严格校验 `8 + n_inst * 12 + str_sz == file_len`。
    pub fn parse_decrypted(name: impl Into<String>, dec: &[u8]) -> LcseResult<Self> {
        let name = name.into();
        if dec.len() < 8 {
            return Err(LcseError::InvalidScript {
                name,
                detail: format!("SNX 头部不足 8B: {}", dec.len()),
            });
        }
        let n_inst = u32::from_le_bytes([dec[0], dec[1], dec[2], dec[3]]) as usize;
        let str_sz = u32::from_le_bytes([dec[4], dec[5], dec[6], dec[7]]) as usize;
        let inst_bytes = n_inst.saturating_mul(12);
        let expected = 8usize.saturating_add(inst_bytes).saturating_add(str_sz);
        if expected != dec.len() {
            return Err(LcseError::InvalidScript {
                name,
                detail: format!(
                    "长度校验失败: 8 + {n_inst}*12 + {str_sz} = {expected} != {}",
                    dec.len()
                ),
            });
        }

        let mut instructions = Vec::with_capacity(n_inst);
        for i in 0..n_inst {
            let base = 8 + i * 12;
            let op = u32::from_le_bytes([dec[base], dec[base + 1], dec[base + 2], dec[base + 3]]);
            let a1 = u32::from_le_bytes([
                dec[base + 4],
                dec[base + 5],
                dec[base + 6],
                dec[base + 7],
            ]);
            let a2 = u32::from_le_bytes([
                dec[base + 8],
                dec[base + 9],
                dec[base + 10],
                dec[base + 11],
            ]);
            instructions.push(SnxInstruction { op, a1, a2 });
        }

        let string_pool = dec[8 + inst_bytes..].to_vec();
        Ok(Self {
            name,
            instructions,
            string_pool,
        })
    }

    /// 按字符串池偏移读取原始 CP932 字节切片（去除末尾 `\0`）。
    pub fn get_pool_str_raw(&self, offset: usize) -> LcseResult<&[u8]> {
        if offset + 4 > self.string_pool.len() {
            return Err(LcseError::InvalidScript {
                name: self.name.clone(),
                detail: format!("字符串池偏移越界: {offset} / {}", self.string_pool.len()),
            });
        }
        let len = u32::from_le_bytes([
            self.string_pool[offset],
            self.string_pool[offset + 1],
            self.string_pool[offset + 2],
            self.string_pool[offset + 3],
        ]) as usize;
        let start = offset + 4;
        let end = start.saturating_add(len);
        if end > self.string_pool.len() {
            return Err(LcseError::InvalidScript {
                name: self.name.clone(),
                detail: format!("字符串长度越界: off={offset}, len={len}"),
            });
        }
        let mut slice = &self.string_pool[start..end];
        while slice.last() == Some(&0) {
            slice = &slice[..slice.len() - 1];
        }
        Ok(slice)
    }

    /// 静态校验本脚本的全部 Opcode 与 Syscall 是否均在已实现规格内。
    pub fn validate_instructions(&self) -> LcseResult<SnxAuditReport> {
        let mut report = SnxAuditReport {
            script_count: 1,
            total_instructions: self.instructions.len(),
            ..Default::default()
        };
        for (pc, inst) in self.instructions.iter().enumerate() {
            let op = Opcode::from_u32(inst.op).ok_or_else(|| LcseError::UnknownOpcode {
                script: self.name.clone(),
                pc,
                opcode: inst.op,
            })?;
            report.used_opcodes.insert(op);
            if op == Opcode::Syscall {
                let sc = SyscallId::from_u32(inst.a1).ok_or_else(|| LcseError::UnknownSyscall {
                    script: self.name.clone(),
                    pc,
                    id: inst.a1,
                })?;
                report.used_syscalls.insert(sc);
                report.total_syscalls += 1;
            }
        }
        Ok(report)
    }
}

/// 静态脚本覆盖审计汇总。
#[derive(Debug, Default, Clone)]
pub struct SnxAuditReport {
    pub script_count: usize,
    pub total_instructions: usize,
    pub total_syscalls: usize,
    pub used_opcodes: std::collections::HashSet<Opcode>,
    pub used_syscalls: std::collections::HashSet<SyscallId>,
}

impl SnxAuditReport {
    pub fn merge(&mut self, other: SnxAuditReport) {
        self.script_count += other.script_count;
        self.total_instructions += other.total_instructions;
        self.total_syscalls += other.total_syscalls;
        self.used_opcodes.extend(other.used_opcodes);
        self.used_syscalls.extend(other.used_syscalls);
    }
}
