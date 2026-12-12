//! LC-ScriptEngine ver.1.661 确定性协程虚拟机（20+2 Opcode + 全部 106 Syscall）。
//!
//! 设计特性：
//! - 100% 确定性驱动：通过 `step(max_ops, dt_ms)` 推进，不依赖系统时钟或阻塞线程；
//! - 完整实现全部 20 个已用 Opcode（含保留的 `DIV`/`MOD`）与全部 106 个已实证 Syscall；
//! - 精准还原 `SC 102` / `SC 85` 主舞台与 RClick 菜单双舞台上下文切换；
//! - 完整落实用户 4 项锁定边界：屏蔽启动全屏弹窗、窗口/全屏接管、结束游戏改为返回标题、独立 JSON 存读档与一键全 CG/回想解锁视图开关。

use std::collections::HashMap;
use std::sync::Arc;

use crate::audio::{directsound_vol_to_db, pan_to_balance, AudioBus};
use crate::error::{LcseError, LcseResult};
use crate::save::{
    CallFrameSnapshot, DisplayMode, GlobalSaveData, IosOptions, JsonSaveStore, MaskSlotSnapshot,
    SaveSlotData, SysButtonSnapshot, MAX_SAVE_SLOTS,
};
use crate::snx::{Necemem, Opcode, SnxScript, SyscallId};
use crate::stage::{
    AudioChannelState, BacklogEntry, ClickableItem, ClickableMap, GraphicEffectKind, LayerState,
    MaskSlotState, MsgWindowState, SaveLoadItem, SaveLoadMap, StageContext, StageState,
    SysButtonState, VmEvent,
};
use crate::text::{MessageToken, TextDecoder, VarLookup};
use crate::vfs::{normalize_asset_key, GameVfs};

/// VM 栈槽（每槽 8B = `{ tag, val }`，严格对齐 `0x46b430`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackValue {
    /// `0=int, 1=bool, 2=str_pool_offset, 3=&int, 4=&bool, 5=&str, 6=&const_int, 7=&const_bool, 8=&const_str, 9=&common_int`
    pub tag: u32,
    pub val: i32,
}

impl StackValue {
    #[inline]
    pub const fn int(v: i32) -> Self {
        Self { tag: 0, val: v }
    }
    #[inline]
    pub const fn bool_val(v: bool) -> Self {
        Self {
            tag: 1,
            val: if v { 1 } else { 0 },
        }
    }
}

/// VM 运行时变量池集合（对应 `NECEMEM` 初始化的 8 个池）。
#[derive(Debug, Clone)]
pub struct VmMemory {
    pub vars_int: Vec<i32>,
    pub vars_bool: Vec<bool>,
    pub vars_str: Vec<Vec<u8>>,
    pub const_int: Vec<i32>,
    pub const_bool: Vec<bool>,
    pub const_str: Vec<Vec<u8>>,
    /// 真实持久化全局整数（不被全解锁视图开关覆写）。
    pub common_int: Vec<i32>,
    /// 全局 30,801 句已读位图。
    pub common_bool: Vec<bool>,
}

impl VmMemory {
    pub fn from_necemem(nece: &Necemem) -> Self {
        Self {
            vars_int: vec![0; nece.n_int],
            vars_bool: vec![false; nece.n_bool],
            vars_str: vec![Vec::new(); nece.n_str],
            const_int: nece.const_int.clone(),
            const_bool: nece.const_bool.clone(),
            const_str: nece.const_str.clone(),
            common_int: vec![0; nece.n_common_int],
            common_bool: vec![false; nece.n_common_bool],
        }
    }
}

impl VarLookup for VmMemory {
    fn lookup_int(&self, idx: usize) -> i32 {
        self.vars_int.get(idx).copied().unwrap_or(0)
    }

    fn lookup_str_raw(&self, idx: usize) -> &[u8] {
        self.vars_str.get(idx).map(Vec::as_slice).unwrap_or(&[])
    }

    fn lookup_common_int(&self, idx: usize) -> i32 {
        self.common_int.get(idx).copied().unwrap_or(0)
    }
}

/// `SC 62..64 / 74 / 103 / 119 / 140 / 143 / 145` 绑定的系统配置 `COM` 索引。
#[derive(Debug, Clone)]
pub struct BoundConfigVars {
    pub screen_mode_com: usize,
    pub effect_enable_com: usize,
    pub instant_msg_com: usize,
    pub auto_speed_com: usize,
    pub skip_mode_com: usize,
    pub rclick_config_com: usize,
    pub voice_stop_com: usize,
    pub cut_in_com: usize,
    pub extra_flag_com: usize,
}

impl Default for BoundConfigVars {
    fn default() -> Self {
        Self {
            screen_mode_com: 3,
            effect_enable_com: 4,
            instant_msg_com: 5,
            auto_speed_com: 6,
            skip_mode_com: 7,
            rclick_config_com: 21,
            voice_stop_com: 23,
            cut_in_com: 97,
            extra_flag_com: 98,
        }
    }
}

/// 调用栈帧。
#[derive(Debug, Clone)]
pub struct CallFrame {
    pub script_name: String,
    pub return_pc: usize,
    pub is_rclick_frame: bool,
    /// 若在 `SC 44` 等异步等待态被右键或 HUD 按钮中断压栈，返回时原地恢复挂起态而不重跑已消参的 Syscall。
    pub suspended_yield: Option<VmYield>,
    /// 该帧中断前所处语句起点 PC（用于 RClick 内 Save 存档后读档重新完整显示当前句）。
    pub resume_stmt_pc: usize,
    /// 弹帧返回父脚本时是否需压入 `(0, 0)` 供父脚本紧随的 `POP(0x0c)` 消费。
    pub push_return_val: bool,
    /// 进入菜单或 HUD 回调中断前的右键使能快照（防止 RCLICK 临时禁用态污染存档）。
    pub saved_rclick_enabled: Option<bool>,
    /// 进入菜单或 HUD 回调中断前的常驻 HUD 按钮状态快照（防止 RCLICK 临时禁灰态污染存档）。
    pub saved_sys_buttons: Option<Vec<SysButtonSnapshot>>,
}

struct CompletedMessageInfo {
    win_id: usize,
    msg_id: usize,
    full_text: String,
    voice_name: Option<String>,
    char_com_idx: Option<usize>,
}

/// 快进（Skip）每句停显节拍（毫秒）：兼顾快速略过与肉眼可读性，并防单帧连跳。
const SKIP_WAIT_MS: u32 = 120;

/// 异步消息展示状态（`SC 44`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMessage {
    pub win_id: usize,
    pub msg_id: usize,
    pub already_read: bool,
    pub tokens: Vec<MessageToken>,
    pub token_index: usize,
    pub char_index: usize,
    pub elapsed_ms: u32,
    pub auto_wait_elapsed_ms: u32,
    pub skip_wait_elapsed_ms: u32,
    pub waiting_click: bool,
    pub voice_name: Option<String>,
    pub voice_char_com_idx: Option<usize>,
    pub full_decoded_text: String,
}

/// 异步弹窗请求（`SC 77`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMsgBox {
    pub title: String,
    pub text: String,
    pub msg_type: i32,
    pub out_var_idx: usize,
}

/// 异步等待热区选择状态（`SC 70` / `SC 99`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMapWait {
    pub out_var_idx: usize,
    pub allow_rclick: bool,
}

/// VM 协程挂起/运行态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmYield {
    /// 可继续推进指令。
    Running,
    /// `SC 14`: 定时等待（不可点击跳过）。
    WaitTimer { target_ms: u32 },
    /// `SC 15`: 等待点击或超时（`ms == 0` 无限等待点击）。
    WaitClickOrTime {
        duration_ms: u32,
        elapsed_ms: u32,
    },
    /// `SC 26`: 转场动画进行中。
    GraphicEffect {
        kind: GraphicEffectKind,
        duration_ms: u32,
        elapsed_ms: u32,
    },
    /// `SC 44`: 逐字演出与等待点击/Auto/Skip。
    Message(PendingMessage),
    /// `SC 60`: 右键隐藏消息框，等待任意点击/右键恢复。
    HideMessageBox,
    /// `SC 70`: 阻塞等待通用 ClickableMap 点击。
    WaitClickableMap(PendingMapWait),
    /// `SC 99`: 阻塞等待 Save/Load 热区点击。
    WaitSaveLoadMap(PendingMapWait),
    /// `SC 82`: Backlog 模态界面。
    BacklogModal,
    /// `SC 77`: 阻塞等待宿主确认弹窗结果。
    MsgBox(PendingMsgBox),
    /// 虚拟机已停止（仅在 `exit_redirects_to_title == false` 时出现）。
    Halted,
}

/// `SC 91` 初始化时记录的标题重置基线。
#[derive(Debug, Clone)]
struct TitleResetSnapshot {
    title_script: String,
    main_layers: Vec<LayerState>,
    main_masks: Vec<MaskSlotState>,
}

/// LC-ScriptEngine 1.661 确定性协程虚拟机。
pub struct LcseVm {
    vfs: Arc<GameVfs>,
    text_decoder: TextDecoder,
    script_cache: HashMap<String, Arc<SnxScript>>,
    current_script: Arc<SnxScript>,
    pc: usize,
    /// 当前值栈归零时记录的语句起点 PC（用于对话挂起期存档精确定位当前句）。
    stmt_start_pc: usize,
    last_line: u32,
    stack: Vec<StackValue>,
    call_stack: Vec<CallFrame>,
    pub memory: VmMemory,
    pub stage: StageState,
    pub bound: BoundConfigVars,
    pub ios_options: IosOptions,
    yield_state: VmYield,
    save_store: Option<JsonSaveStore>,
    /// 由 `SC 13` 记录的逻辑毫秒时间戳。
    clock_ms: u64,
    timer_base_ms: u64,
    /// 确定性伪随机状态（`SC 104`）。
    rng_state: u64,
    /// 标题回归基线（`SC 91` / `SC 92`）。
    title_snapshot: Option<TitleResetSnapshot>,
    /// 最近一句台词原文（用于存档摘要）。
    last_summary_text: String,
    last_message_win: usize,
    last_message_raw_decoded: String,
    /// 当前逻辑时间戳字符串（由宿主注入，默认确定性占位符）。
    current_timestamp_label: String,
}

impl LcseVm {
    /// 从只读 `GameVfs` 初始化虚拟机，自动解析 `NECEMEM` 并从 `INIT` 脚本启动。
    pub fn new(vfs: Arc<GameVfs>, save_store: Option<JsonSaveStore>) -> LcseResult<Self> {
        // 加载 UIF 975 外字替换表（优先原盘 uif_config.json，缺失时回退内置表）
        let text_decoder = vfs
            .find_root_file("uif_config.json")
            .and_then(|p| TextDecoder::from_uif_config_file(p).ok())
            .unwrap_or_default();

        // 解析 NECEMEM 常量与变量池配置
        let nece_enc = vfs.get_snx_encrypted("NECEMEM")?;
        let nece = Necemem::parse_encrypted(nece_enc)?;
        let mut memory = VmMemory::from_necemem(&nece);
        let mut ios_options = IosOptions::default();

        // 尝试从独立 JSON 载入全局配置与已读/解锁进度
        if let Some(store) = &save_store {
            if let Some(global) = store.load_global()? {
                let copy_len = memory.common_int.len().min(global.common_int.len());
                memory.common_int[..copy_len].copy_from_slice(&global.common_int[..copy_len]);
                memory.common_bool = global.expand_common_bool(memory.common_bool.len());
                ios_options = global.ios_options;
                // 保持 COM[3] 与 display_mode 一致
                if memory.common_int.len() > 3 {
                    memory.common_int[3] = ios_options.display_mode.to_com3();
                }
            }
        }

        let init_script = load_script_from_vfs(&vfs, "INIT")?;
        let mut script_cache = HashMap::new();
        script_cache.insert("INIT".to_string(), Arc::clone(&init_script));

        Ok(Self {
            vfs,
            text_decoder,
            script_cache,
            current_script: init_script,
            pc: 0,
            stmt_start_pc: 0,
            last_line: 0,
            stack: Vec::with_capacity(1024),
            call_stack: Vec::with_capacity(16),
            memory,
            stage: StageState::default(),
            bound: BoundConfigVars::default(),
            ios_options,
            yield_state: VmYield::Running,
            save_store,
            clock_ms: 0,
            timer_base_ms: 0,
            rng_state: 0x1661_CAFE_BEEF_0001,
            title_snapshot: None,
            last_summary_text: String::new(),
            last_message_win: 1,
            last_message_raw_decoded: String::new(),
            current_timestamp_label: "01/01 00:00".to_string(),
        })
    }

    #[inline]
    pub fn current_script_name(&self) -> &str {
        &self.current_script.name
    }

    #[inline]
    pub fn pc(&self) -> usize {
        self.pc
    }

    #[inline]
    pub fn call_stack_depth(&self) -> usize {
        self.call_stack.len()
    }

    #[inline]
    pub fn stack_len(&self) -> usize {
        self.stack.len()
    }

    #[inline]
    pub fn yield_state(&self) -> &VmYield {
        &self.yield_state
    }

    #[inline]
    pub fn text_decoder(&self) -> &TextDecoder {
        &self.text_decoder
    }

    /// 供宿主注入真实存档时间戳标签（如 `"12/12 04:20"`）。
    pub fn set_timestamp_label(&mut self, label: impl Into<String>) {
        self.current_timestamp_label = label.into();
    }

    /// 一键全 CG / 全回想解锁视图开关（绝不修改底层真实 `common_int` 进度）。
    /// 若当前正处于标题或鉴赏菜单热区，自动从当前脚本 `pc=0` 即时重建热区使 Extra/CG/回想按钮立刻生效。
    pub fn set_unlock_all_view(&mut self, enabled: bool) -> LcseResult<()> {
        let changed = self.ios_options.unlock_all_cg_and_recollection != enabled;
        self.ios_options.unlock_all_cg_and_recollection = enabled;
        self.persist_global_json()?;
        if changed && !self.stage.in_rclick_menu {
            let cur = self.current_script.name.to_ascii_lowercase();
            let is_unlock_ui = matches!(
                cur.as_str(),
                "_title000" | "_omake" | "_ex_cg_mode" | "_ex_rem_mode"
            );
            if is_unlock_ui && matches!(self.yield_state, VmYield::WaitClickableMap(_)) {
                self.stage.main_stage.clickable_map = None;
                self.stage.sys_btn_hovered_id = None;
                self.stack.clear();
                self.pc = 0;
                self.stmt_start_pc = 0;
                self.yield_state = VmYield::Running;
                for _ in 0..64 {
                    self.step(5_000, 16)?;
                    match self.yield_state {
                        VmYield::WaitClickableMap(_) => break,
                        VmYield::GraphicEffect { .. } | VmYield::WaitClickOrTime { .. } => {
                            self.submit_click();
                        }
                        _ => {}
                    }
                }
                self.stage.dirty.mark_all();
            }
        }
        Ok(())
    }

    /// 切换显示模式（同步更新 `COM[3]` 并通知宿主）。
    pub fn set_display_mode(&mut self, mode: DisplayMode) -> LcseResult<()> {
        self.ios_options.display_mode = mode;
        let idx = self.bound.screen_mode_com;
        if let Some(slot) = self.memory.common_int.get_mut(idx) {
            *slot = mode.to_com3();
        }
        self.stage.dirty.display_mode = true;
        self.stage.events.push(VmEvent::DisplayModeChanged(mode));
        self.persist_global_json()
    }

    /// 读取生效的 `common_int[idx]`（自动叠合全 CG / 全回想解锁视图开关）。
    #[inline]
    pub fn read_common_int_effective(&self, idx: usize) -> i32 {
        if self.ios_options.unlock_all_cg_and_recollection
            && GlobalSaveData::is_unlock_view_index(idx)
        {
            return 1;
        }
        self.memory.common_int.get(idx).copied().unwrap_or(0)
    }

    /// 导出全局 JSON 数据（仅包含底层真实进度与 `ios_options`）。
    pub fn export_global_save(&self) -> GlobalSaveData {
        let mut data =
            GlobalSaveData::new(self.memory.common_int.len(), self.memory.common_bool.len());
        data.common_int.clone_from(&self.memory.common_int);
        data.pack_common_bool(&self.memory.common_bool);
        data.ios_options = self.ios_options.clone();
        data
    }

    /// 持久化全局配置至独立 JSON（若未配置 `save_store` 则静默成功）。
    pub fn persist_global_json(&self) -> LcseResult<()> {
        if let Some(store) = &self.save_store {
            let data = self.export_global_save();
            store.save_global(&data)?;
        }
        Ok(())
    }

    /// 确定性推进虚拟机：先推进逻辑时钟与异步协程，再在 `Running` 状态下最多执行 `max_ops` 条字节码。
    pub fn step(&mut self, max_ops: usize, dt_ms: u32) -> LcseResult<&VmYield> {
        self.clock_ms = self.clock_ms.saturating_add(dt_ms as u64);
        self.advance_async(dt_ms)?;

        let mut executed = 0usize;
        while matches!(self.yield_state, VmYield::Running) && executed < max_ops {
            self.step_one_instruction()?;
            executed += 1;
        }
        Ok(&self.yield_state)
    }

    /// 推进当前异步挂起状态。
    fn advance_async(&mut self, dt_ms: u32) -> LcseResult<()> {
        match &mut self.yield_state {
            VmYield::WaitTimer { target_ms } => {
                let elapsed = self.clock_ms.saturating_sub(self.timer_base_ms);
                if elapsed >= *target_ms as u64 || self.stage.skip_active {
                    let result = if self.stage.skip_active { 1 } else { 0 };
                    self.finish_async_syscall(StackValue::int(result));
                }
            }
            VmYield::WaitClickOrTime {
                duration_ms,
                elapsed_ms,
            } => {
                *elapsed_ms = elapsed_ms.saturating_add(dt_ms);
                let auto_done = self.stage.auto_active && *duration_ms == 0 && *elapsed_ms >= 800;
                let timer_done = *duration_ms > 0 && *elapsed_ms >= *duration_ms;
                if self.stage.skip_active {
                    self.finish_async_syscall(StackValue::int(1));
                } else if timer_done || auto_done {
                    self.finish_async_syscall(StackValue::int(0));
                }
            }
            VmYield::GraphicEffect {
                duration_ms,
                elapsed_ms,
                ..
            } => {
                *elapsed_ms = elapsed_ms.saturating_add(dt_ms);
                if *elapsed_ms >= *duration_ms || self.stage.skip_active {
                    self.finish_async_syscall(StackValue::int(0));
                }
            }
            VmYield::Message(_) => {
                self.advance_message_async(dt_ms);
            }
            _ => {}
        }
        Ok(())
    }

    /// 推进 `SC 44` 逐字演出、控制码与 Skip/Auto 逻辑。
    fn advance_message_async(&mut self, dt_ms: u32) {
        let instant_flag = self
            .memory
            .common_int
            .get(self.bound.instant_msg_com)
            .copied()
            .unwrap_or(0)
            != 0;
        let skip_all = self
            .memory
            .common_int
            .get(self.bound.skip_mode_com)
            .copied()
            .unwrap_or(0)
            != 0;
        let auto_wait_ms = self
            .memory
            .common_int
            .get(self.bound.auto_speed_com)
            .copied()
            .unwrap_or(200)
            .max(0) as u32;

        let mut completed_info: Option<CompletedMessageInfo> = None;

        if let VmYield::Message(msg) = &mut self.yield_state {
            // 若在仅已读 Skip 模式下遇到未读句，自动关闭 Skip（严格对齐 0x44e43c）
            if self.stage.skip_active && !skip_all && !msg.already_read {
                self.stage.skip_active = false;
                msg.skip_wait_elapsed_ms = 0;
            }
            let fast_skip = self.stage.skip_active && (skip_all || msg.already_read);
            let char_interval = self
                .stage
                .msg_windows
                .get(msg.win_id)
                .map(|w| w.speed_ms.max(0) as u32)
                .unwrap_or(40);
            let instant = instant_flag || fast_skip || char_interval == 0;

            if msg.waiting_click {
                if fast_skip {
                    msg.skip_wait_elapsed_ms = msg.skip_wait_elapsed_ms.saturating_add(dt_ms);
                    msg.auto_wait_elapsed_ms = 0;
                    if msg.skip_wait_elapsed_ms >= SKIP_WAIT_MS {
                        msg.waiting_click = false;
                        msg.token_index += 1;
                        msg.skip_wait_elapsed_ms = 0;
                    }
                } else if self.stage.auto_active {
                    msg.skip_wait_elapsed_ms = 0;
                    msg.auto_wait_elapsed_ms = msg.auto_wait_elapsed_ms.saturating_add(dt_ms);
                    // Auto 等待：基准 400ms + auto_speed * 4（保证 10 档差异明显且确定性）
                    let threshold = 400u32.saturating_add(auto_wait_ms.saturating_mul(4));
                    if msg.auto_wait_elapsed_ms >= threshold {
                        msg.waiting_click = false;
                        msg.token_index += 1;
                        msg.auto_wait_elapsed_ms = 0;
                    }
                } else {
                    msg.skip_wait_elapsed_ms = 0;
                }
            }

            if !msg.waiting_click {
                msg.elapsed_ms = msg.elapsed_ms.saturating_add(dt_ms);
                while msg.token_index < msg.tokens.len() {
                    match &msg.tokens[msg.token_index] {
                        MessageToken::ClearWindow => {
                            if let Some(win) = self.stage.msg_windows.get_mut(msg.win_id) {
                                win.visible_text.clear();
                                win.waiting_click = false;
                            }
                            self.stage.dirty.messages = true;
                            msg.token_index += 1;
                        }
                        MessageToken::NewLine => {
                            if let Some(win) = self.stage.msg_windows.get_mut(msg.win_id) {
                                win.visible_text.push('\n');
                            }
                            self.stage.dirty.messages = true;
                            msg.token_index += 1;
                        }
                        MessageToken::WaitClick => {
                            // 无论是否处于快进，均先停显整句等待点击或 SKIP_WAIT_MS 节拍，避免单帧连吞多句
                            msg.waiting_click = true;
                            msg.skip_wait_elapsed_ms = 0;
                            if let Some(win) = self.stage.msg_windows.get_mut(msg.win_id) {
                                win.waiting_click = true;
                            }
                            self.stage.dirty.messages = true;
                            break;
                        }
                        MessageToken::Text(segment) => {
                            let chars: Vec<char> = segment.chars().collect();
                            if instant {
                                if let Some(win) = self.stage.msg_windows.get_mut(msg.win_id) {
                                    for &ch in &chars[msg.char_index..] {
                                        win.visible_text.push(ch);
                                    }
                                }
                                msg.char_index = 0;
                                msg.token_index += 1;
                                self.stage.dirty.messages = true;
                            } else {
                                let step_chars = msg
                                    .elapsed_ms
                                    .checked_div(char_interval)
                                    .map(|v| v as usize)
                                    .unwrap_or(chars.len());
                                if step_chars == 0 {
                                    break;
                                }
                                msg.elapsed_ms %= char_interval;
                                let take_end = (msg.char_index + step_chars).min(chars.len());
                                if let Some(win) = self.stage.msg_windows.get_mut(msg.win_id) {
                                    for &ch in &chars[msg.char_index..take_end] {
                                        win.visible_text.push(ch);
                                    }
                                }
                                self.stage.dirty.messages = true;
                                msg.char_index = take_end;
                                if msg.char_index >= chars.len() {
                                    msg.char_index = 0;
                                    msg.token_index += 1;
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }

                if !msg.waiting_click && msg.token_index >= msg.tokens.len() {
                    completed_info = Some(CompletedMessageInfo {
                        win_id: msg.win_id,
                        msg_id: msg.msg_id,
                        full_text: msg.full_decoded_text.clone(),
                        voice_name: msg.voice_name.clone(),
                        char_com_idx: msg.voice_char_com_idx,
                    });
                }
            }
        }

        if let Some(CompletedMessageInfo {
            win_id,
            msg_id,
            full_text,
            voice_name,
            char_com_idx,
        }) = completed_info
        {
            if let Some(slot) = self.memory.common_bool.get_mut(msg_id) {
                *slot = true;
            }
            if let Some(win) = self.stage.msg_windows.get_mut(win_id) {
                win.waiting_click = false;
                if win.log_enabled {
                    let summary = TextDecoder::plain_summary(&full_text);
                    if !summary.is_empty() {
                        self.last_summary_text = summary.clone();
                        self.last_message_win = win_id;
                        self.last_message_raw_decoded = full_text;
                        self.stage.backlog.push_entry(BacklogEntry {
                            msg_id,
                            text: summary,
                            voice_name,
                            voice_char_com_idx: char_com_idx,
                        });
                        self.stage.dirty.backlog = true;
                    }
                }
            }
            self.finish_async_syscall(StackValue::int(0));
        }
    }

    /// 玩家左键/单指轻点确认输入。
    pub fn submit_click(&mut self) {
        match &mut self.yield_state {
            VmYield::HideMessageBox => {
                self.stage.message_box_hidden = false;
                self.stage.dirty.message_box_hidden = true;
                self.stage.dirty.layers = true;
                self.finish_async_syscall(StackValue::int(0));
            }
            VmYield::WaitClickOrTime { .. } => {
                self.finish_async_syscall(StackValue::int(1));
            }
            VmYield::GraphicEffect { .. } => {
                self.finish_async_syscall(StackValue::int(1));
            }
            VmYield::Message(msg) => {
                if msg.waiting_click {
                    msg.waiting_click = false;
                    msg.token_index += 1;
                    msg.auto_wait_elapsed_ms = 0;
                    if let Some(win) = self.stage.msg_windows.get_mut(msg.win_id) {
                        win.waiting_click = false;
                    }
                    // 推进完剩余的 ClearWindow(\x03) 等立即标记
                    self.advance_message_async(0);
                } else {
                    // 正在逐字输出时点击 → 瞬间补全当前段直至下一个 WaitClick
                    let win_id = msg.win_id;
                    while msg.token_index < msg.tokens.len() {
                        match &msg.tokens[msg.token_index] {
                            MessageToken::Text(seg) => {
                                let chars: Vec<char> = seg.chars().collect();
                                if let Some(win) = self.stage.msg_windows.get_mut(win_id) {
                                    for &ch in &chars[msg.char_index..] {
                                        win.visible_text.push(ch);
                                    }
                                }
                                msg.char_index = 0;
                                msg.token_index += 1;
                                self.stage.dirty.messages = true;
                            }
                            MessageToken::NewLine => {
                                if let Some(win) = self.stage.msg_windows.get_mut(win_id) {
                                    win.visible_text.push('\n');
                                }
                                msg.token_index += 1;
                                self.stage.dirty.messages = true;
                            }
                            MessageToken::WaitClick => {
                                msg.waiting_click = true;
                                if let Some(win) = self.stage.msg_windows.get_mut(win_id) {
                                    win.waiting_click = true;
                                }
                                self.stage.dirty.messages = true;
                                break;
                            }
                            MessageToken::ClearWindow => {
                                if let Some(win) = self.stage.msg_windows.get_mut(win_id) {
                                    win.visible_text.clear();
                                }
                                msg.token_index += 1;
                                self.stage.dirty.messages = true;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// 玩家右键 / 双指轻点输入（隐框恢复 / ClickableMap 返回 `-1` / Backlog 关闭 / 剧情中唤起 RCLICK）。
    pub fn submit_rclick(&mut self) -> LcseResult<bool> {
        match self.yield_state.clone() {
            VmYield::HideMessageBox => {
                self.stage.message_box_hidden = false;
                self.stage.dirty.message_box_hidden = true;
                self.stage.dirty.layers = true;
                self.finish_async_syscall(StackValue::int(0));
                Ok(true)
            }
            VmYield::BacklogModal => {
                self.stage.backlog.visible = false;
                self.stage.dirty.backlog = true;
                self.finish_async_syscall(StackValue::int(0));
                Ok(true)
            }
            VmYield::WaitClickableMap(wait) if wait.allow_rclick => {
                if let Some(slot) = self.memory.vars_int.get_mut(wait.out_var_idx) {
                    *slot = -1;
                }
                self.finish_async_syscall(StackValue::int(0));
                Ok(true)
            }
            VmYield::WaitSaveLoadMap(wait) if wait.allow_rclick => {
                if let Some(slot) = self.memory.vars_int.get_mut(wait.out_var_idx) {
                    *slot = -1;
                }
                self.finish_async_syscall(StackValue::int(0));
                Ok(true)
            }
            VmYield::Message(_) if self.stage.rclick_enabled && !self.stage.in_rclick_menu => {
                self.enter_rclick_menu_internal()?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// 向 `SC 70 (WaitClickableMap)` 提交选中的热区索引（`-1` 为取消/右键返回）。
    pub fn submit_clickable_choice(&mut self, index: i32) -> bool {
        if let VmYield::WaitClickableMap(wait) = self.yield_state.clone() {
            if let Some(slot) = self.memory.vars_int.get_mut(wait.out_var_idx) {
                *slot = index;
            }
            self.finish_async_syscall(StackValue::int(0));
            true
        } else {
            false
        }
    }

    /// 按 `800×600` 逻辑坐标点击当前 ClickableMap 或 SaveLoadMap。
    pub fn submit_logical_tap(&mut self, x: i32, y: i32) -> LcseResult<bool> {
        // 非热区/模态期间（含快进间隙的 Running/WaitTimer/GraphicEffect/Message），单击舞台任意非 HUD 按钮区立即停 Skip/Auto
        if (self.stage.skip_active || self.stage.auto_active)
            && !matches!(
                self.yield_state,
                VmYield::WaitClickableMap(_)
                    | VmYield::WaitSaveLoadMap(_)
                    | VmYield::BacklogModal
                    | VmYield::MsgBox(_)
            )
        {
            let hit_sys_btn = matches!(self.yield_state, VmYield::Message(_))
                && self.stage.sys_buttons.iter().any(|b| b.hit_test(x, y));
            if !hit_sys_btn {
                self.stage.skip_active = false;
                self.stage.auto_active = false;
                if let VmYield::Message(msg) = &mut self.yield_state {
                    msg.skip_wait_elapsed_ms = 0;
                }
                return Ok(true);
            }
        }
        match self.yield_state.clone() {
            VmYield::WaitClickableMap(wait) => {
                let hit = self
                    .stage
                    .active_stage()
                    .clickable_map
                    .as_ref()
                    .and_then(|m| m.hit_test(x, y));
                if let Some(idx) = hit {
                    let click_se = self.stage.active_stage().clickable_map.as_ref().map(|m| {
                        (m.click_se_ch, m.click_se_name.clone())
                    });
                    if let Some((ch, name)) = click_se {
                        if ch >= 0 && !name.is_empty() {
                            self.play_audio_channel(ch as usize, &name, false);
                        }
                    }
                    if let Some(slot) = self.memory.vars_int.get_mut(wait.out_var_idx) {
                        *slot = idx as i32;
                    }
                    self.finish_async_syscall(StackValue::int(0));
                    return Ok(true);
                }
                Ok(false)
            }
            VmYield::WaitSaveLoadMap(wait) => {
                let hit = self
                    .stage
                    .active_stage()
                    .save_load_map
                    .as_ref()
                    .and_then(|m| m.hit_test(x, y));
                if let Some(idx) = hit {
                    let click_se = self.stage.active_stage().save_load_map.as_ref().map(|m| {
                        (m.click_se_ch, m.click_se_name.clone())
                    });
                    if let Some((ch, name)) = click_se {
                        if ch >= 0 && !name.is_empty() {
                            self.play_audio_channel(ch as usize, &name, false);
                        }
                    }
                    if let Some(slot) = self.memory.vars_int.get_mut(wait.out_var_idx) {
                        *slot = idx as i32;
                    }
                    self.finish_async_syscall(StackValue::int(0));
                    return Ok(true);
                }
                Ok(false)
            }
            VmYield::Message(_) => {
                // 先检查常驻 HUD 按钮是否被点中
                let btn_hit = self
                    .stage
                    .sys_buttons
                    .iter()
                    .find(|b| b.hit_test(x, y))
                    .map(|b| (b.id, b.click_se.0, b.click_se.1.clone()));
                if let Some((btn_id, se_ch, se_name)) = btn_hit {
                    if se_ch >= 0 && !se_name.is_empty() {
                        self.play_audio_channel(se_ch as usize, &se_name, false);
                    }
                    return self.trigger_sys_button(btn_id);
                }
                // 快进或自动播放期间单击舞台非按钮区：立刻停止快进/自动播放（不误跳当前对白）
                if self.stage.skip_active || self.stage.auto_active {
                    self.stage.skip_active = false;
                    self.stage.auto_active = false;
                    if let VmYield::Message(msg) = &mut self.yield_state {
                        msg.skip_wait_elapsed_ms = 0;
                    }
                    return Ok(true);
                }
                self.submit_click();
                Ok(true)
            }
            VmYield::HideMessageBox | VmYield::WaitClickOrTime { .. } | VmYield::GraphicEffect { .. } => {
                self.submit_click();
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// 向 `SC 99 (WaitSaveLoadMap)` 提交选中项索引。
    pub fn submit_saveload_choice(&mut self, index: i32) -> bool {
        if let VmYield::WaitSaveLoadMap(wait) = self.yield_state.clone() {
            if let Some(slot) = self.memory.vars_int.get_mut(wait.out_var_idx) {
                *slot = index;
            }
            self.finish_async_syscall(StackValue::int(0));
            true
        } else {
            false
        }
    }

    /// 向 `SC 77 (MsgBox)` 提交用户选择结果（`yes = true` 写 `1`，`false` 写 `0`）。
    pub fn submit_msgbox_result(&mut self, yes: bool) -> bool {
        if let VmYield::MsgBox(req) = self.yield_state.clone() {
            if let Some(slot) = self.memory.vars_int.get_mut(req.out_var_idx) {
                *slot = if yes { 1 } else { 0 };
            }
            self.finish_async_syscall(StackValue::int(0));
            true
        } else {
            false
        }
    }

    /// 触发指定常驻 HUD 系统按钮（调用其绑定的 `_SB_*` 子脚本）。
    pub fn trigger_sys_button(&mut self, btn_id: usize) -> LcseResult<bool> {
        let Some(btn) = self.stage.sys_buttons.get(btn_id) else {
            return Ok(false);
        };
        if !btn.visible || !btn.enabled || btn.callback_script.is_empty() {
            return Ok(false);
        }
        let script_name = btn.callback_script.clone();
        // 仅在消息等待态允许中断压栈进入系统按钮子脚本
        if matches!(self.yield_state, VmYield::Message(_)) {
            if self.stage.sys_btn_hovered_id.take().is_some() {
                self.stage.dirty.sys_buttons = true;
            }
            let saved_rclick = self.stage.rclick_enabled;
            let saved_btns = self.snapshot_sys_buttons();
            let suspended = std::mem::replace(&mut self.yield_state, VmYield::Running);
            self.call_stack.push(CallFrame {
                script_name: self.current_script.name.clone(),
                return_pc: self.pc,
                is_rclick_frame: false,
                suspended_yield: Some(suspended),
                resume_stmt_pc: self.stmt_start_pc,
                push_return_val: false,
                saved_rclick_enabled: Some(saved_rclick),
                saved_sys_buttons: Some(saved_btns),
            });
            self.current_script = self.load_script_cached(&script_name)?;
            self.pc = 0;
            self.stmt_start_pc = 0;
            return Ok(true);
        }
        Ok(false)
    }

    /// 手动关闭 Backlog 模态界面。
    pub fn close_backlog(&mut self) -> bool {
        if matches!(self.yield_state, VmYield::BacklogModal) {
            self.stage.backlog.visible = false;
            self.stage.dirty.backlog = true;
            self.finish_async_syscall(StackValue::int(0));
            true
        } else {
            false
        }
    }

    /// 重播指定 Backlog 条目语音。
    pub fn replay_backlog_entry(&mut self, entry_idx: usize) -> bool {
        let Some(entry) = self.stage.backlog.entries.get(entry_idx).cloned() else {
            return false;
        };
        if let Some(voice) = entry.voice_name {
            let voice_ch = self
                .stage
                .msg_windows
                .get(self.last_message_win)
                .map(|w| w.voice_channel)
                .filter(|&c| c >= 0)
                .unwrap_or(3) as usize;
            return self.stage.trigger_voice_playback(
                voice_ch,
                &voice,
                entry.voice_char_com_idx,
                &self.memory.common_int,
            );
        }
        false
    }

    /// 按 `800×600` 逻辑坐标更新当前热区（ClickableMap / SaveLoadMap / Message 态 SysButtons）悬停索引并按需播放悬停音效。
    pub fn update_logical_hover(&mut self, x: i32, y: i32) -> bool {
        let in_bounds = (0..crate::stage::LOGICAL_WIDTH).contains(&x)
            && (0..crate::stage::LOGICAL_HEIGHT).contains(&y);
        match self.yield_state {
            VmYield::WaitClickableMap(_) => {
                if self.stage.sys_btn_hovered_id.take().is_some() {
                    self.stage.dirty.sys_buttons = true;
                }
                let mut changed = false;
                let mut play_se: Option<(usize, String)> = None;
                if let Some(map) = self.stage.active_stage_mut().clickable_map.as_mut() {
                    let new_hit = if in_bounds { map.hit_test(x, y) } else { None };
                    if map.hovered_index != new_hit {
                        map.hovered_index = new_hit;
                        changed = true;
                        if new_hit.is_some()
                            && map.hover_se_ch >= 0
                            && !map.hover_se_name.is_empty()
                        {
                            play_se = Some((map.hover_se_ch as usize, map.hover_se_name.clone()));
                        }
                    }
                }
                if changed {
                    self.stage.dirty.clickable_map = true;
                    if let Some((ch, name)) = play_se {
                        self.play_audio_channel(ch, &name, false);
                    }
                }
                changed
            }
            VmYield::WaitSaveLoadMap(_) => {
                if self.stage.sys_btn_hovered_id.take().is_some() {
                    self.stage.dirty.sys_buttons = true;
                }
                let mut changed = false;
                let mut play_se: Option<(usize, String)> = None;
                if let Some(map) = self.stage.active_stage_mut().save_load_map.as_mut() {
                    let new_hit = if in_bounds { map.hit_test(x, y) } else { None };
                    if map.hovered_index != new_hit {
                        map.hovered_index = new_hit;
                        changed = true;
                        if new_hit.is_some()
                            && map.hover_se_ch >= 0
                            && !map.hover_se_name.is_empty()
                        {
                            play_se = Some((map.hover_se_ch as usize, map.hover_se_name.clone()));
                        }
                    }
                }
                if changed {
                    self.stage.dirty.save_load_map = true;
                    if let Some((ch, name)) = play_se {
                        self.play_audio_channel(ch, &name, false);
                    }
                }
                changed
            }
            VmYield::Message(_) => {
                let sys_visible = !self.stage.in_rclick_menu
                    && !self.stage.message_box_hidden
                    && !self.stage.backlog.visible
                    && self.stage.active_stage().clickable_map.is_none()
                    && self.stage.active_stage().save_load_map.is_none();
                let new_hit = if in_bounds && sys_visible {
                    self.stage
                        .sys_buttons
                        .iter()
                        .find(|b| b.hit_test(x, y))
                        .map(|b| b.id)
                } else {
                    None
                };
                if self.stage.sys_btn_hovered_id != new_hit {
                    self.stage.sys_btn_hovered_id = new_hit;
                    self.stage.dirty.sys_buttons = true;
                    if let Some(id) = new_hit {
                        let hover_se = self
                            .stage
                            .sys_buttons
                            .get(id)
                            .map(|b| b.hover_se.clone());
                        if let Some((ch, name)) = hover_se {
                            if ch >= 0 && !name.is_empty() {
                                self.play_audio_channel(ch as usize, &name, false);
                            }
                        }
                    }
                    true
                } else {
                    false
                }
            }
            _ => {
                if self.stage.sys_btn_hovered_id.take().is_some() {
                    self.stage.dirty.sys_buttons = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// 持久化侧边栏折叠状态。
    pub fn set_sidebar_collapsed(&mut self, collapsed: bool) -> LcseResult<()> {
        self.ios_options.sidebar_collapsed = collapsed;
        self.persist_global_json()
    }

    /// 显式开关快进状态（如长按手势/侧边栏快捷按钮）。
    pub fn set_skip_active(&mut self, active: bool) {
        self.stage.skip_active = active;
        if active {
            self.stage.auto_active = false;
            // 开启快进时立刻中断当前语音通道，防止快进期间旧语音拖尾或高频切句积压爆音
            for w in &self.stage.msg_windows {
                if w.voice_channel >= 0 {
                    let vch = w.voice_channel as usize;
                    if self.stage.audio_channels.get(vch).is_some_and(|c| c.playing) {
                        self.stage.audio_channels[vch].playing = false;
                        self.stage.events.push(VmEvent::StopAudio { channel: vch });
                    }
                }
            }
        } else if let VmYield::Message(msg) = &mut self.yield_state {
            msg.skip_wait_elapsed_ms = 0;
        }
    }

    /// 显式开关自动播放状态。
    pub fn set_auto_active(&mut self, active: bool) {
        self.stage.auto_active = active;
        if active {
            self.stage.skip_active = false;
        }
    }

    /// 切换隐框状态（供侧边栏快捷按钮或手势触发）。
    pub fn toggle_hide_message_box(&mut self) -> LcseResult<bool> {
        match self.yield_state {
            VmYield::HideMessageBox => {
                self.submit_click();
                Ok(true)
            }
            VmYield::Message(_) => {
                let erase_id = self.stage.sys_btn_erase_id;
                if self.trigger_sys_button(erase_id)? {
                    return Ok(true);
                }
                self.stage.message_box_hidden = !self.stage.message_box_hidden;
                self.stage.dirty.message_box_hidden = true;
                self.stage.dirty.layers = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// 上滑手势 / 侧边栏快捷打开 Backlog 履历。
    pub fn open_backlog_shortcut(&mut self) -> LcseResult<bool> {
        if matches!(self.yield_state, VmYield::Message(_)) {
            let backlog_id = self.stage.sys_btn_backlog_id;
            return self.trigger_sys_button(backlog_id);
        }
        Ok(false)
    }

    /// 滚动 Backlog 履历（负数上滚，正数下滚）。
    pub fn scroll_backlog(&mut self, delta: i32) {
        if delta < 0 {
            for _ in 0..delta.unsigned_abs() {
                self.stage.backlog.scroll_up();
            }
        } else if delta > 0 {
            for _ in 0..delta {
                self.stage.backlog.scroll_down();
            }
        }
        self.stage.dirty.backlog = true;
    }

    /// 直接安全返回标题界面。
    pub fn return_to_title(&mut self) -> LcseResult<()> {
        self.return_to_title_internal()
    }

    /// 立刻将当前进度保存至独立 JSON 槽位（禁止在 Backlog/MsgBox 模态窗口中非法存盘）。
    pub fn save_slot_now(&mut self, slot_index: usize) -> LcseResult<()> {
        if matches!(self.yield_state, VmYield::BacklogModal | VmYield::MsgBox(_))
            || self.stage.backlog.visible
        {
            return Err(LcseError::SaveError(
                "模态窗口打开期间禁止执行存盘".to_string(),
            ));
        }
        let data = self.capture_save_slot(slot_index);
        if let Some(store) = &self.save_store {
            store.save_slot(&data)?;
        }
        self.persist_global_json()?;
        self.stage
            .events
            .push(VmEvent::SaveCompleted { slot_index });
        Ok(())
    }

    /// 立刻从独立 JSON 槽位读档恢复。
    pub fn load_slot_now(&mut self, slot_index: usize) -> LcseResult<()> {
        let data = if let Some(store) = &self.save_store {
            store.load_slot(slot_index)?
        } else {
            return Err(LcseError::SaveError("未配置独立 JSON 存档目录".to_string()));
        };
        self.restore_save_slot(&data)
    }

    /// 枚举指定页（`0..9`）的 10 个存档槽位摘要。
    pub fn list_save_page(&self, page: usize) -> Vec<crate::save::SaveSlotSummary> {
        if let Some(store) = &self.save_store {
            store.list_page_summaries(page)
        } else {
            Vec::new()
        }
    }

    /// 通知 VM 某个声道的非循环音频已播放完毕（清空 playing 标记）。
    pub fn notify_audio_finished(&mut self, channel: usize) {
        if let Some(ch) = self.stage.audio_channels.get_mut(channel) {
            if !ch.looping {
                ch.playing = false;
            }
        }
    }

    /// 压栈调用指定子脚本并立即进入运行态（用于自动化验证 `_CAMSHOTCOUNTDOWN` 等剧情内嵌脚本）。
    pub fn call_script_sub(&mut self, script_name: &str) -> LcseResult<()> {
        let suspended = if matches!(self.yield_state, VmYield::Running) {
            None
        } else {
            Some(std::mem::replace(&mut self.yield_state, VmYield::Running))
        };
        let return_pc = if suspended.is_some() {
            self.pc
        } else {
            self.pc + 1
        };
        self.call_stack.push(CallFrame {
            script_name: self.current_script.name.clone(),
            return_pc,
            is_rclick_frame: false,
            suspended_yield: suspended,
            resume_stmt_pc: self.stmt_start_pc,
            push_return_val: false,
            saved_rclick_enabled: None,
            saved_sys_buttons: None,
        });
        self.current_script = self.load_script_cached(script_name)?;
        self.pc = 0;
        self.stmt_start_pc = 0;
        self.yield_state = VmYield::Running;
        Ok(())
    }

    /// 捕获当前完整剧情存档快照（支持子脚本调用栈内任意句无损恢复）。
    fn snapshot_sys_buttons(&self) -> Vec<SysButtonSnapshot> {
        self.stage
            .sys_buttons
            .iter()
            .map(|b| SysButtonSnapshot {
                visible: b.visible,
                enabled: b.enabled,
            })
            .collect()
    }

    pub fn capture_save_slot(&self, slot_index: usize) -> SaveSlotData {
        // 若当前处于由主舞台 Message 中断压栈的常驻 HUD 按钮脚本（_SB_Save/_SB_Load/_SB_RClickButton）或 RClick 菜单内，
        // 必须穿透全部中间过渡帧，直达被挂起的主舞台剧情帧（suspended_yield.is_some()），严禁将 _SB_* 或菜单临时禁用态存为恢复入口。
        let (script_name, pc, call_stack, saved_rclick_opt, saved_btns_opt) = if let Some(pos) =
            self.call_stack
                .iter()
                .position(|f| f.suspended_yield.is_some())
        {
            let resume = &self.call_stack[pos];
            let frames = self.call_stack[..pos]
                .iter()
                .map(|f| CallFrameSnapshot {
                    script_name: f.script_name.clone(),
                    return_pc: f.return_pc,
                })
                .collect();
            (
                resume.script_name.clone(),
                resume.resume_stmt_pc,
                frames,
                resume.saved_rclick_enabled,
                resume.saved_sys_buttons.clone(),
            )
        } else if self.stage.in_rclick_menu {
            if let Some(pos) = self.call_stack.iter().rposition(|f| f.is_rclick_frame) {
                let resume = &self.call_stack[pos];
                let frames = self.call_stack[..pos]
                    .iter()
                    .map(|f| CallFrameSnapshot {
                        script_name: f.script_name.clone(),
                        return_pc: f.return_pc,
                    })
                    .collect();
                let save_pc = if resume.suspended_yield.is_some() {
                    resume.resume_stmt_pc
                } else {
                    resume.return_pc
                };
                (
                    resume.script_name.clone(),
                    save_pc,
                    frames,
                    resume.saved_rclick_enabled,
                    resume.saved_sys_buttons.clone(),
                )
            } else {
                (
                    self.current_script.name.clone(),
                    self.stmt_start_pc,
                    self.call_stack
                        .iter()
                        .map(|f| CallFrameSnapshot {
                            script_name: f.script_name.clone(),
                            return_pc: f.return_pc,
                        })
                        .collect(),
                    None,
                    None,
                )
            }
        } else {
            let save_pc = if matches!(self.yield_state, VmYield::Message(_)) {
                self.stmt_start_pc
            } else {
                self.pc
            };
            (
                self.current_script.name.clone(),
                save_pc,
                self.call_stack
                    .iter()
                    .map(|f| CallFrameSnapshot {
                        script_name: f.script_name.clone(),
                        return_pc: f.return_pc,
                    })
                    .collect(),
                None,
                None,
            )
        };

        let main_layers = self
            .stage
            .main_stage
            .layers
            .iter()
            .map(LayerState::to_snapshot)
            .collect();
        let main_masks = self
            .stage
            .main_stage
            .masks
            .iter()
            .map(|m| MaskSlotSnapshot {
                image_name: m.image_name.clone(),
            })
            .collect();
        let audio_channels = self
            .stage
            .audio_channels
            .iter()
            .map(AudioChannelState::to_snapshot)
            .collect();

        let (last_voice_name, last_voice_char_com_idx) = self
            .stage
            .msg_windows
            .get(self.last_message_win)
            .map(|w| (w.last_voice_name.clone(), w.last_voice_char_com_idx))
            .unwrap_or((None, None));

        let sys_buttons_state = saved_btns_opt.unwrap_or_else(|| self.snapshot_sys_buttons());
        let rclick_enabled = saved_rclick_opt.unwrap_or(self.stage.rclick_enabled);

        SaveSlotData {
            schema_version: 1,
            slot_index,
            timestamp: self.current_timestamp_label.clone(),
            summary_text: self.last_summary_text.clone(),
            script_name,
            pc,
            call_stack,
            vars_int: self.memory.vars_int.clone(),
            vars_bool: self.memory.vars_bool.clone(),
            vars_str_raw: self.memory.vars_str.clone(),
            main_layers,
            main_masks,
            audio_channels,
            last_message_win: self.last_message_win,
            last_message_text: self.last_message_raw_decoded.clone(),
            last_voice_name,
            last_voice_char_com_idx,
            thumb_png_base64: None,
            sys_buttons_state,
            rclick_enabled,
        }
    }

    /// 从 JSON 存档快照无损恢复 VM 状态（完整还原脚本/PC/调用栈/变量/图层/遮罩/循环音频/HUD按钮/右键使能）。
    pub fn restore_save_slot(&mut self, data: &SaveSlotData) -> LcseResult<()> {
        self.stage.in_rclick_menu = false;
        self.stage.rclick_stage = StageContext::default();
        self.stage.main_stage.clickable_map = None;
        self.stage.main_stage.save_load_map = None;
        self.stage.backlog.visible = false;
        self.stage.message_box_hidden = false;
        self.stage.skip_active = false;
        self.stage.auto_active = false;
        self.stage.sys_btn_hovered_id = None;

        // 清空全部消息窗残留文本，防止读档切景残留旧句
        for win in &mut self.stage.msg_windows {
            win.visible_text.clear();
            win.waiting_click = false;
        }

        // 还原常驻 HUD 系统按钮状态与右键菜单开关（向后兼容旧存档及自愈在 RCLICK 菜单禁用态拍下的历史坏档）
        let all_visible_disabled = !data.sys_buttons_state.is_empty()
            && data.sys_buttons_state.iter().any(|s| s.visible)
            && data.sys_buttons_state.iter().all(|s| !s.enabled);
        let heal_hud_from_menu = all_visible_disabled
            || data.script_name.to_ascii_uppercase().starts_with("_SB_");
        self.stage.rclick_enabled = if heal_hud_from_menu {
            true
        } else {
            data.rclick_enabled
        };
        if !data.sys_buttons_state.is_empty() {
            for (btn, snap) in self
                .stage
                .sys_buttons
                .iter_mut()
                .zip(data.sys_buttons_state.iter())
            {
                btn.visible = snap.visible;
                btn.enabled = if heal_hud_from_menu && snap.visible && !btn.callback_script.is_empty() {
                    true
                } else {
                    snap.enabled
                };
            }
        } else {
            for btn in &mut self.stage.sys_buttons {
                if btn.w > 0 && btn.h > 0 && !btn.callback_script.is_empty() {
                    btn.visible = true;
                    btn.enabled = true;
                }
            }
        }

        // 停止当前全部声道，随后重播快照中处于播放态的循环音轨（BGM/BGV）
        for ch in 0..self.stage.audio_channels.len() {
            if self.stage.audio_channels[ch].playing {
                self.stage.audio_channels[ch].playing = false;
                self.stage.events.push(VmEvent::StopAudio { channel: ch });
            }
        }

        // 向后兼容自愈：若读取到历史误存为 `_SB_*` 过渡脚本的存档，自动回退到其挂起的主剧情父帧并对齐安全语句起点
        let mut restore_script = data.script_name.clone();
        let mut restore_pc = data.pc;
        let mut restore_frames = data.call_stack.clone();
        let mut healed_from_sb = false;
        while restore_script.to_ascii_uppercase().starts_with("_SB_") {
            if let Some(parent) = restore_frames.pop() {
                restore_script = parent.script_name;
                restore_pc = parent.return_pc;
                healed_from_sb = true;
            } else {
                break;
            }
        }

        self.current_script = self.load_script_cached(&restore_script)?;
        let mut safe_pc = restore_pc.min(self.current_script.instructions.len());
        if healed_from_sb {
            // 若旧档父帧 return_pc 停在挂起的 Syscall（参数已弹出）上，跳过该 Syscall 及紧随的 Pop 以防空栈下溢
            if self
                .current_script
                .instructions
                .get(safe_pc)
                .is_some_and(|i| Opcode::from_u32(i.op) == Some(Opcode::Syscall))
            {
                safe_pc = (safe_pc + 1).min(self.current_script.instructions.len());
                if self
                    .current_script
                    .instructions
                    .get(safe_pc)
                    .is_some_and(|i| Opcode::from_u32(i.op) == Some(Opcode::Pop))
                {
                    safe_pc = (safe_pc + 1).min(self.current_script.instructions.len());
                }
            }
        }
        self.pc = safe_pc;
        self.stmt_start_pc = self.pc;
        self.stack.clear();
        self.call_stack = restore_frames
            .iter()
            .map(|f| CallFrame {
                script_name: f.script_name.clone(),
                return_pc: f.return_pc,
                is_rclick_frame: false,
                suspended_yield: None,
                resume_stmt_pc: f.return_pc,
                push_return_val: true,
                saved_rclick_enabled: None,
                saved_sys_buttons: None,
            })
            .collect();

        let n_int = self.memory.vars_int.len().min(data.vars_int.len());
        self.memory.vars_int[..n_int].copy_from_slice(&data.vars_int[..n_int]);
        let n_bool = self.memory.vars_bool.len().min(data.vars_bool.len());
        self.memory.vars_bool[..n_bool].copy_from_slice(&data.vars_bool[..n_bool]);
        let n_str = self.memory.vars_str.len().min(data.vars_str_raw.len());
        for i in 0..n_str {
            self.memory.vars_str[i].clone_from(&data.vars_str_raw[i]);
        }

        if !data.main_layers.is_empty() {
            self.stage.main_stage.layers = data
                .main_layers
                .iter()
                .map(LayerState::from_snapshot)
                .collect();
        }
        if !data.main_masks.is_empty() {
            self.stage.main_stage.masks = data
                .main_masks
                .iter()
                .map(|m| MaskSlotState {
                    image_name: m.image_name.clone(),
                })
                .collect();
        }

        for (ch, snap) in data.audio_channels.iter().enumerate() {
            if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                chan.pack_id = snap.pack_id;
                chan.external_stream = snap.external_stream;
                chan.sound_name = snap.sound_name.clone();
                chan.looping = snap.looping;
                chan.playing = false;
            }
            if snap.playing && snap.looping {
                if let Some(name) = &snap.sound_name {
                    self.play_audio_channel(ch, name, true);
                }
            }
        }

        self.last_message_win = data.last_message_win;
        self.last_message_raw_decoded = data.last_message_text.clone();
        self.last_summary_text = data.summary_text.clone();
        if let Some(win) = self.stage.msg_windows.get_mut(data.last_message_win) {
            win.last_voice_name = data.last_voice_name.clone();
            win.last_voice_char_com_idx = data.last_voice_char_com_idx;
        }

        self.stage.dirty.mark_all();
        self.stage.events.push(VmEvent::LoadCompleted {
            slot_index: data.slot_index,
        });
        self.yield_state = VmYield::Running;
        Ok(())
    }

    // ==================== 核心字节码解释器 ====================

    fn step_one_instruction(&mut self) -> LcseResult<()> {
        if self.pc >= self.current_script.instructions.len() {
            return self.handle_halt_or_redirect();
        }
        if self.stack.is_empty() {
            self.stmt_start_pc = self.pc;
        }
        let inst = self.current_script.instructions[self.pc];
        let op = Opcode::from_u32(inst.op).ok_or_else(|| LcseError::UnknownOpcode {
            script: self.current_script.name.clone(),
            pc: self.pc,
            opcode: inst.op,
        })?;

        match op {
            Opcode::Halt => {
                self.handle_halt_or_redirect()?;
            }
            Opcode::Add => {
                let rhs = self.pop_int()?;
                let lhs = self.pop_int()?;
                self.stack.push(StackValue::int(lhs.wrapping_add(rhs)));
                self.pc += 1;
            }
            Opcode::Sub => {
                let rhs = self.pop_int()?;
                let lhs = self.pop_int()?;
                self.stack.push(StackValue::int(lhs.wrapping_sub(rhs)));
                self.pc += 1;
            }
            Opcode::Mul => {
                let rhs = self.pop_int()?;
                let lhs = self.pop_int()?;
                self.stack.push(StackValue::int(lhs.wrapping_mul(rhs)));
                self.pc += 1;
            }
            Opcode::Div => {
                let rhs = self.pop_int()?;
                let lhs = self.pop_int()?;
                if rhs == 0 {
                    return Err(self.runtime_err("DIV 除零错误"));
                }
                self.stack.push(StackValue::int(lhs.wrapping_div(rhs)));
                self.pc += 1;
            }
            Opcode::Mod => {
                let rhs = self.pop_int()?;
                let lhs = self.pop_int()?;
                if rhs == 0 {
                    return Err(self.runtime_err("MOD 除零错误"));
                }
                self.stack.push(StackValue::int(lhs.wrapping_rem(rhs)));
                self.pc += 1;
            }
            Opcode::Neg => {
                let x = self.pop_int()?;
                self.stack.push(StackValue::int(x.wrapping_neg()));
                self.pc += 1;
            }
            Opcode::Cmp => {
                let rhs = self.pop_int_or_bool()?;
                let lhs = self.pop_int_or_bool()?;
                let res = match inst.a1 {
                    0 => lhs == rhs,
                    1 => lhs != rhs,
                    2 => lhs < rhs,
                    3 => lhs <= rhs,
                    4 => lhs > rhs,
                    5 => lhs >= rhs,
                    other => return Err(self.runtime_err(format!("未知 CMP 比较符 {other}"))),
                };
                self.stack.push(StackValue::bool_val(res));
                self.pc += 1;
            }
            Opcode::Jmp => {
                let target = inst.a2 as usize;
                if target >= self.current_script.instructions.len() {
                    return Err(self.runtime_err(format!("JMP 越界: {target}")));
                }
                self.pc = target;
            }
            Opcode::Jnz => {
                let cond = self.pop_int_or_bool()?;
                if cond != 0 {
                    if inst.a1 != 0 {
                        self.stack.push(StackValue::bool_val(true));
                    }
                    let target = inst.a2 as usize;
                    if target >= self.current_script.instructions.len() {
                        return Err(self.runtime_err(format!("JNZ 越界: {target}")));
                    }
                    self.pc = target;
                } else {
                    self.pc += 1;
                }
            }
            Opcode::Jz => {
                let cond = self.pop_int_or_bool()?;
                if cond == 0 {
                    if inst.a1 != 0 {
                        self.stack.push(StackValue::bool_val(false));
                    }
                    let target = inst.a2 as usize;
                    if target >= self.current_script.instructions.len() {
                        return Err(self.runtime_err(format!("JZ 越界: {target}")));
                    }
                    self.pc = target;
                } else {
                    self.pc += 1;
                }
            }
            Opcode::Assign => {
                let rhs = self.pop_raw()?;
                let lhs = self.pop_raw()?;
                self.execute_assign(lhs, rhs)?;
                self.stack.push(StackValue::int(1));
                self.pc += 1;
            }
            Opcode::Pop => {
                self.pop_raw()?;
                self.pc += 1;
            }
            Opcode::Syscall => {
                let sc = SyscallId::from_u32(inst.a1).ok_or_else(|| LcseError::UnknownSyscall {
                    script: self.current_script.name.clone(),
                    pc: self.pc,
                    id: inst.a1,
                })?;
                self.dispatch_syscall(sc)?;
            }
            Opcode::Return => {
                if let Some(frame) = self.call_stack.pop() {
                    if frame.is_rclick_frame && self.stage.in_rclick_menu {
                        self.leave_rclick_menu_internal();
                    }
                    self.current_script = self.load_script_cached(&frame.script_name)?;
                    self.pc = frame.return_pc;
                    self.stmt_start_pc = frame.resume_stmt_pc;
                    if frame.push_return_val {
                        self.stack.push(StackValue::int(0));
                    }
                    if let Some(suspended) = frame.suspended_yield {
                        self.yield_state = suspended;
                    }
                } else {
                    self.handle_halt_or_redirect()?;
                }
            }
            Opcode::PushVar => {
                let scope = inst.a2;
                let addr = self.resolve_scope_addr(inst.a1, scope)?;
                let val = match scope >> 1 {
                    0 => StackValue::int(self.memory.vars_int.get(addr).copied().unwrap_or(0)),
                    1 => StackValue::bool_val(
                        self.memory.vars_bool.get(addr).copied().unwrap_or(false),
                    ),
                    2 => StackValue {
                        tag: 5,
                        val: addr as i32,
                    },
                    3 => StackValue::int(self.memory.const_int.get(addr).copied().unwrap_or(0)),
                    4 => StackValue::bool_val(
                        self.memory.const_bool.get(addr).copied().unwrap_or(false),
                    ),
                    5 => StackValue {
                        tag: 8,
                        val: addr as i32,
                    },
                    6 => StackValue::int(self.read_common_int_effective(addr)),
                    other => return Err(self.runtime_err(format!("未知 PUSH_VAR scope {other}"))),
                };
                self.stack.push(val);
                self.pc += 1;
            }
            Opcode::PushRef => {
                let scope = inst.a2;
                let addr = self.resolve_scope_addr(inst.a1, scope)?;
                let tag = (scope >> 1) + 3;
                self.stack.push(StackValue {
                    tag,
                    val: addr as i32,
                });
                self.pc += 1;
            }
            Opcode::PushImm => {
                self.stack.push(StackValue {
                    tag: inst.a1,
                    val: inst.a2 as i32,
                });
                self.pc += 1;
            }
            Opcode::Inc => {
                let lval = self.pop_raw()?;
                let new_val = self.mutate_inc_dec(lval, 1)?;
                self.stack.push(StackValue::int(new_val));
                self.pc += 1;
            }
            Opcode::Dec => {
                let lval = self.pop_raw()?;
                let new_val = self.mutate_inc_dec(lval, -1)?;
                self.stack.push(StackValue::int(new_val));
                self.pc += 1;
            }
            Opcode::Nop => {
                self.pc += 1;
            }
            Opcode::Line => {
                self.last_line = inst.a1;
                self.pc += 1;
            }
        }
        Ok(())
    }

    fn handle_halt_or_redirect(&mut self) -> LcseResult<()> {
        if self.ios_options.exit_redirects_to_title && self.title_snapshot.is_some() {
            self.stage.events.push(VmEvent::ExitRedirectedToTitle);
            self.return_to_title_internal()?;
            return Ok(());
        }
        self.yield_state = VmYield::Halted;
        Ok(())
    }

    fn resolve_scope_addr(&mut self, base: u32, scope: u32) -> LcseResult<usize> {
        let addr = if (scope & 1) != 0 {
            let idx = self.pop_int()?;
            (base as i32).wrapping_add(idx)
        } else {
            base as i32
        };
        if addr < 0 {
            return Err(self.runtime_err(format!("变量下标为负: {addr} (scope={scope})")));
        }
        Ok(addr as usize)
    }

    fn execute_assign(&mut self, lhs: StackValue, rhs: StackValue) -> LcseResult<()> {
        let idx = lhs.val as usize;
        match lhs.tag {
            3 => {
                let v = self.resolve_value_int(rhs)?;
                if let Some(slot) = self.memory.vars_int.get_mut(idx) {
                    *slot = v;
                }
            }
            4 => {
                let v = self.resolve_value_bool(rhs)?;
                if let Some(slot) = self.memory.vars_bool.get_mut(idx) {
                    *slot = v;
                }
            }
            5 => {
                let bytes = self.resolve_raw_str_bytes(rhs)?;
                if let Some(slot) = self.memory.vars_str.get_mut(idx) {
                    *slot = bytes;
                }
            }
            9 => {
                let v = self.resolve_value_int(rhs)?;
                if let Some(slot) = self.memory.common_int.get_mut(idx) {
                    *slot = v;
                }
                if idx == self.bound.screen_mode_com {
                    self.ios_options.display_mode = DisplayMode::from_com3(v);
                }
            }
            6..=8 => {
                return Err(self.runtime_err(format!("试图写入只读常量槽 tag={}", lhs.tag)));
            }
            other => {
                return Err(self.runtime_err(format!("无效 ASSIGN 左值 tag={other}")));
            }
        }
        Ok(())
    }

    fn mutate_inc_dec(&mut self, lval: StackValue, delta: i32) -> LcseResult<i32> {
        let idx = lval.val as usize;
        match lval.tag {
            3 => {
                if let Some(slot) = self.memory.vars_int.get_mut(idx) {
                    *slot = slot.wrapping_add(delta);
                    Ok(*slot)
                } else {
                    Err(self.runtime_err(format!("INC/DEC int[{idx}] 越界")))
                }
            }
            9 => {
                if let Some(slot) = self.memory.common_int.get_mut(idx) {
                    *slot = slot.wrapping_add(delta);
                    Ok(*slot)
                } else {
                    Err(self.runtime_err(format!("INC/DEC common_int[{idx}] 越界")))
                }
            }
            other => Err(self.runtime_err(format!("INC/DEC 不支持 tag={other}"))),
        }
    }

    // ==================== 全部 106 Syscall 分发实现 ====================

    fn dispatch_syscall(&mut self, sc: SyscallId) -> LcseResult<()> {
        match sc {
            // ---------- 3.1 流程控制、系统初始化与计时 ----------
            SyscallId::LoadSnx => {
                let name = self.pop_internal_str()?;
                self.call_stack.clear();
                self.current_script = self.load_script_cached(&name)?;
                self.pc = 0;
                self.stmt_start_pc = 0;
                // 注意：LoadSNX 不压栈返回值（严格对齐 0x443f28）
            }
            SyscallId::CallSnx => {
                let name = self.pop_internal_str()?;
                self.call_stack.push(CallFrame {
                    script_name: self.current_script.name.clone(),
                    return_pc: self.pc + 1,
                    is_rclick_frame: false,
                    suspended_yield: None,
                    resume_stmt_pc: self.pc + 1,
                    push_return_val: true,
                    saved_rclick_enabled: None,
                    saved_sys_buttons: None,
                });
                self.current_script = self.load_script_cached(&name)?;
                self.pc = 0;
                self.stmt_start_pc = 0;
            }
            SyscallId::SetWindowTitle => {
                let title = self.pop_display_str()?;
                self.stage.window_title = title.clone();
                self.stage.events.push(VmEvent::WindowTitleChanged(title));
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ResetTimer => {
                self.timer_base_ms = self.clock_ms;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::WaitTimer => {
                let ms = self.pop_int()?.max(0) as u32;
                self.yield_state = VmYield::WaitTimer { target_ms: ms };
            }
            SyscallId::WaitClickOrTime => {
                let ms = self.pop_int()?.max(0) as u32;
                self.yield_state = VmYield::WaitClickOrTime {
                    duration_ms: ms,
                    elapsed_ms: 0,
                };
            }
            SyscallId::MsgBox => {
                let out_ref = self.pop_raw()?;
                let msg_type = self.pop_int()?;
                let title = self.pop_display_str()?;
                let text = self.pop_display_str()?;
                let out_idx = out_ref.val.max(0) as usize;

                // 锁定需求 1：屏蔽启动全屏询问弹窗
                let is_startup_fullscreen = self.ios_options.suppress_startup_fullscreen_prompt
                    && (self.current_script.name.eq_ignore_ascii_case("INIT")
                        || text.contains("全屏模式"));
                if is_startup_fullscreen {
                    if let Some(slot) = self.memory.vars_int.get_mut(out_idx) {
                        *slot = 0;
                    }
                    self.stage
                        .events
                        .push(VmEvent::StartupFullscreenPromptSuppressed);
                    self.finish_sync_syscall(StackValue::int(0));
                } else {
                    self.stage.events.push(VmEvent::MsgBoxRequested {
                        title: title.clone(),
                        text: text.clone(),
                        msg_type,
                    });
                    self.yield_state = VmYield::MsgBox(PendingMsgBox {
                        title,
                        text,
                        msg_type,
                        out_var_idx: out_idx,
                    });
                }
            }
            SyscallId::OpenExternal => {
                let wait = self.pop_bool()?;
                let target = self.pop_internal_str()?;
                self.stage
                    .events
                    .push(VmEvent::OpenExternal { target, wait });
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::InitInput => {
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::PopCallStack => {
                let _ = self.call_stack.pop();
                self.finish_sync_syscall(StackValue::int(0));
            }

            // ---------- 3.2 图层、RGB+Mask 合成与转场特效 ----------
            SyscallId::AllocLayers => {
                let count = self.pop_int()?.max(0) as usize;
                self.stage.active_stage_mut().layers = vec![LayerState::default(); count];
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::AllocLayerMasks => {
                let count = self.pop_int()?.max(0) as usize;
                self.stage.active_stage_mut().masks = vec![MaskSlotState::default(); count];
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::LoadLayer => {
                let img = self.pop_internal_str()?;
                let layer_idx = self.pop_int()? as usize;
                if let Some(layer) = self.stage.active_stage_mut().layers.get_mut(layer_idx) {
                    layer.image_name = Some(img);
                }
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::LoadLayerMask => {
                let img = self.pop_internal_str()?;
                let slot_idx = self.pop_int()? as usize;
                if let Some(mask) = self.stage.active_stage_mut().masks.get_mut(slot_idx) {
                    mask.image_name = Some(img);
                }
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetLayerVisible => {
                let vis = self.pop_bool()?;
                let layer_idx = self.pop_int()? as usize;
                if let Some(layer) = self.stage.active_stage_mut().layers.get_mut(layer_idx) {
                    layer.visible = vis;
                }
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetLayerPos => {
                let y = self.pop_int()?;
                let x = self.pop_int()?;
                let layer_idx = self.pop_int()? as usize;
                if let Some(layer) = self.stage.active_stage_mut().layers.get_mut(layer_idx) {
                    layer.x = x;
                    layer.y = y;
                }
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetLayerSrcRect => {
                let h = self.pop_int()?;
                let w = self.pop_int()?;
                let sy = self.pop_int()?;
                let sx = self.pop_int()?;
                let layer_idx = self.pop_int()? as usize;
                if let Some(layer) = self.stage.active_stage_mut().layers.get_mut(layer_idx) {
                    layer.src_x = sx;
                    layer.src_y = sy;
                    layer.src_w = w;
                    layer.src_h = h;
                }
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindLayerMask => {
                let mask_slot = self.pop_int()?;
                let layer_idx = self.pop_int()? as usize;
                if let Some(layer) = self.stage.active_stage_mut().layers.get_mut(layer_idx) {
                    layer.mask_slot = mask_slot;
                }
                self.stage.dirty.layers = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::GraphicEffect => {
                self.handle_sc26_graphic_effect()?;
            }
            SyscallId::SetDefaultEffectSpeed => {
                let spd = self.pop_int()?;
                self.stage.default_effect_speed = spd;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetLayerHideWithMsg => {
                let flag = self.pop_bool()?;
                let layer_idx = self.pop_int()? as usize;
                if let Some(layer) = self.stage.active_stage_mut().layers.get_mut(layer_idx) {
                    layer.hide_with_msg = flag;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ReloadLayerMask => {
                let img = self.pop_internal_str()?;
                let slot_idx = self.pop_int()? as usize;
                if let Some(mask) = self.stage.main_stage.masks.get_mut(slot_idx) {
                    mask.image_name = Some(img);
                }
                self.stage.dirty.layers = true;
                let _ = self.persist_global_json();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ShowCutIn => {
                let layer_idx = self.pop_int()? as usize;
                let cut_in_on = self
                    .memory
                    .common_int
                    .get(self.bound.cut_in_com)
                    .copied()
                    .unwrap_or(1)
                    != 0;
                if let Some(layer) = self.stage.main_stage.layers.get_mut(layer_idx) {
                    layer.visible = cut_in_on;
                }
                self.stage.dirty.layers = true;
                self.stage.events.push(VmEvent::ShowCutIn {
                    layer: layer_idx,
                    shown: cut_in_on,
                });
                let _ = self.persist_global_json();
                self.finish_sync_syscall(StackValue::int(0));
            }

            // ---------- 3.3 消息窗口与文本渲染 ----------
            SyscallId::AllocMsgWindows => {
                let count = self.pop_int()?.max(0) as usize;
                self.stage.msg_windows = vec![MsgWindowState::default(); count];
                self.stage.dirty.messages = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgFont => {
                let weight = self.pop_int()?;
                let size = self.pop_int()?;
                let face = self.pop_display_str()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    // UIF 覆写为 WenQuanYi Micro Hei，保留逻辑字号与粗细
                    let trimmed = face.trim();
                    win.font_face = if trimmed.is_empty() || trimmed.contains("哥特") {
                        "WenQuanYi Micro Hei".to_string()
                    } else {
                        trimmed.to_string()
                    };
                    win.font_size = size;
                    win.font_weight = weight;
                }
                self.stage.dirty.messages = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgFontStyle => {
                let strike = self.pop_bool()?;
                let under = self.pop_bool()?;
                let italic = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.italic = italic;
                    win.underline = under;
                    win.strikeout = strike;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgShadow => {
                let on = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.shadow = on;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgOutline => {
                let on = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.outline = on;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgAntiAlias => {
                let on = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.anti_alias = on;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgColor => {
                let b = self.pop_int()?.clamp(0, 255) as u8;
                let g = self.pop_int()?.clamp(0, 255) as u8;
                let r = self.pop_int()?.clamp(0, 255) as u8;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.color = (r, g, b);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgShadowColor => {
                let b = self.pop_int()?.clamp(0, 255) as u8;
                let g = self.pop_int()?.clamp(0, 255) as u8;
                let r = self.pop_int()?.clamp(0, 255) as u8;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.shadow_color = (r, g, b);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgShadowOffset => {
                let oy = self.pop_int()?;
                let ox = self.pop_int()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.shadow_offset = (ox, oy);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgRect => {
                let rh = self.pop_int()?;
                let rw = self.pop_int()?;
                let ry = self.pop_int()?;
                let rx = self.pop_int()?;
                let h1 = self.pop_int()?;
                let w1 = self.pop_int()?;
                let y = self.pop_int()?;
                let x = self.pop_int()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.rect = (x, y, w1, h1);
                    win.inner_rect = (rx, ry, rw, rh);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgLineSpace => {
                let px = self.pop_int()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.line_space = px;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgWordWrap => {
                let on = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.word_wrap = on;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgKinsoku => {
                let on = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.kinsoku = on;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgLogEnable => {
                let on = self.pop_bool()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.log_enabled = on;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgSpeed => {
                let ms = self.pop_int()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.speed_ms = ms;
                }
                let _ = self.persist_global_json();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::DrawMessage => {
                self.handle_sc44_draw_message()?;
            }
            SyscallId::BindMsgVoiceChannel => {
                let ch = self.pop_int()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.voice_channel = ch;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetMsgCharSpace => {
                let cy = self.pop_int()?;
                let cx = self.pop_int()?;
                let w = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get_mut(w) {
                    win.char_space = (cx, cy);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }

            // ---------- 3.4 音频系统 ----------
            SyscallId::AllocAudioChannels => {
                let n = self.pop_int()?.max(0) as usize;
                self.stage.audio_channels = (0..n).map(AudioChannelState::new).collect();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindAudioPack => {
                let pack_id = self.pop_int()?;
                let ch = self.pop_int()? as usize;
                if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                    chan.pack_id = pack_id;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetAudioStreamMode => {
                let ext = self.pop_bool()?;
                let ch = self.pop_int()? as usize;
                if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                    chan.external_stream = ext;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::PlaySound => {
                let looping = self.pop_bool()?;
                let name = self.pop_internal_str()?;
                let ch = self.pop_int()? as usize;
                self.play_audio_channel(ch, &name, looping);
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::AllocSoundPacks => {
                let n = self.pop_int()?.max(0) as usize;
                self.stage.sound_packs = vec![String::new(); n];
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::MountSoundPack => {
                let name = self.pop_internal_str()?;
                let idx = self.pop_int()? as usize;
                if let Some(slot) = self.stage.sound_packs.get_mut(idx) {
                    *slot = name;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::StopSound => {
                let ch = self.pop_int()? as usize;
                if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                    chan.playing = false;
                }
                self.stage.dirty.audio = true;
                self.stage.events.push(VmEvent::StopAudio { channel: ch });
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ApplyChannelVolume => {
                let ch = self.pop_int()? as usize;
                self.stage.refresh_channel_volume(ch, &self.memory.common_int);
                let _ = self.persist_global_json();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ReplayVoice => {
                let win_id = self.pop_int()? as usize;
                if let Some(win) = self.stage.msg_windows.get(win_id).cloned() {
                    if let Some(vname) = win.last_voice_name {
                        let vch = if win.voice_channel >= 0 {
                            win.voice_channel as usize
                        } else {
                            3
                        };
                        self.stage.trigger_voice_playback(
                            vch,
                            &vname,
                            win.last_voice_char_com_idx,
                            &self.memory.common_int,
                        );
                    }
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::FadeOutSound => {
                let ms = self.pop_int()?.max(0) as u32;
                let ch = self.pop_int()? as usize;
                if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                    chan.playing = false;
                }
                self.stage.dirty.audio = true;
                self.stage.events.push(VmEvent::FadeOutAudio {
                    channel: ch,
                    duration_ms: ms,
                });
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindChannelPanVar => {
                let com_ref = self.pop_raw()?;
                let ch = self.pop_int()? as usize;
                if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                    chan.pan_com_idx = Some(com_ref.val.max(0) as usize);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ApplyChannelPan => {
                let ch = self.pop_int()? as usize;
                self.stage.refresh_channel_pan(ch, &self.memory.common_int);
                self.finish_sync_syscall(StackValue::int(0));
            }

            // ---------- 3.5 常驻 HUD、Backlog、RClick 与热区 ----------
            SyscallId::AllocSysBtns => {
                let n = self.pop_int()?.max(0) as usize;
                self.stage.sys_buttons = (0..n)
                    .map(|id| SysButtonState {
                        id,
                        ..Default::default()
                    })
                    .collect();
                self.stage.dirty.sys_buttons = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSysBtnLayer => {
                let layer = self.pop_int()?.max(0) as usize;
                self.stage.sys_btn_layer = layer;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSysBtnVisible => {
                let vis = self.pop_bool()?;
                let id = self.pop_int()? as usize;
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.visible = vis;
                }
                self.stage.dirty.sys_buttons = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSysBtnEnable => {
                let en = self.pop_bool()?;
                let id = self.pop_int()? as usize;
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.enabled = en;
                }
                self.stage.dirty.sys_buttons = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::DefineSysBtn => {
                let hotkey = self.pop_int()?;
                let script = self.pop_internal_str()?;
                let h = self.pop_int()?;
                let w = self.pop_int()?;
                let sy = self.pop_int()?;
                let sx = self.pop_int()?;
                let y = self.pop_int()?;
                let x = self.pop_int()?;
                let id = self.pop_int()? as usize;
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.x = x;
                    btn.y = y;
                    btn.sx = sx;
                    btn.sy = sy;
                    btn.w = w;
                    btn.h = h;
                    btn.callback_script = script;
                    btn.hotkey = hotkey;
                }
                self.stage.dirty.sys_buttons = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSysBtnSound => {
                let s2 = self.pop_internal_str()?;
                let ch2 = self.pop_int()?;
                let s1 = self.pop_internal_str()?;
                let ch1 = self.pop_int()?;
                let id = self.pop_int()? as usize;
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.hover_se = (ch1, s1);
                    btn.click_se = (ch2, s2);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::HideMessageBoxMode => {
                self.stage.message_box_hidden = true;
                self.stage.dirty.message_box_hidden = true;
                self.stage.dirty.layers = true;
                self.yield_state = VmYield::HideMessageBox;
            }
            SyscallId::CreateClickableMap => {
                self.handle_sc68_create_clickable_map()?;
            }
            SyscallId::ClearClickableMap => {
                self.stage.active_stage_mut().clickable_map = None;
                self.stage.dirty.clickable_map = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::WaitClickableMap => {
                let allow_rclick = self.pop_bool()?;
                let out_ref = self.pop_raw()?;
                self.stage.skip_active = false;
                self.stage.auto_active = false;
                self.yield_state = VmYield::WaitClickableMap(PendingMapWait {
                    out_var_idx: out_ref.val.max(0) as usize,
                    allow_rclick,
                });
            }
            SyscallId::SetClickableMapItem => {
                let enabled = self.pop_bool()?;
                let h = self.pop_int()?;
                let w = self.pop_int()?;
                let sy = self.pop_int()?;
                let sx = self.pop_int()?;
                let y = self.pop_int()?;
                let x = self.pop_int()?;
                let idx = self.pop_int()? as usize;
                if let Some(cmap) = self.stage.active_stage_mut().clickable_map.as_mut() {
                    if let Some(item) = cmap.items.get_mut(idx) {
                        item.x = x;
                        item.y = y;
                        item.sx = sx;
                        item.sy = sy;
                        item.w = w;
                        item.h = h;
                        item.enabled = enabled;
                    }
                }
                self.stage.dirty.clickable_map = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetRClickEnable => {
                self.stage.rclick_enabled = self.pop_bool()?;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ToggleSkipMode => {
                self.stage.skip_active = !self.stage.skip_active;
                if self.stage.skip_active {
                    self.stage.auto_active = false;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::InitBacklog => {
                let bg_layer = self.pop_int()?.max(0) as usize;
                let win_id = self.pop_int()?.max(0) as usize;
                self.stage.backlog.window_id = win_id;
                self.stage.backlog.bg_layer = bg_layer;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetBacklogVoiceIcon => {
                let h = self.pop_int()?;
                let w = self.pop_int()?;
                let sy = self.pop_int()?;
                let sx = self.pop_int()?;
                let layer = self.pop_int()?.max(0) as usize;
                self.stage.backlog.voice_icon_layer = layer;
                self.stage.backlog.voice_icon_rect = (sx, sy, w, h);
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::RunBacklogModal => {
                self.stage.backlog.visible = true;
                self.stage.dirty.backlog = true;
                self.yield_state = VmYield::BacklogModal;
            }
            SyscallId::BacklogScrollUp => {
                self.stage.backlog.scroll_up();
                self.stage.dirty.backlog = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BacklogScrollDown => {
                self.stage.backlog.scroll_down();
                self.stage.dirty.backlog = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::LeaveRClickMenu => {
                self.leave_rclick_menu_internal();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetBacklogScrollWrap => {
                self.stage.backlog.scroll_wrap = self.pop_bool()?;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSysBtnEraseId => {
                self.stage.sys_btn_erase_id = self.pop_int()?.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSysBtnBacklogId => {
                self.stage.sys_btn_backlog_id = self.pop_int()?.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSpecialFlag => {
                let flag = self.pop_bool()?;
                let idx = self.pop_int()?.max(0) as usize;
                if let Some(slot) = self.stage.special_flags.get_mut(idx) {
                    *slot = flag;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::EnterRClickMenu => {
                let _is_rclick = self.pop_bool()?;
                self.enter_rclick_menu_internal()?;
            }
            SyscallId::ToggleAutoMode => {
                self.stage.auto_active = !self.stage.auto_active;
                if self.stage.auto_active {
                    self.stage.skip_active = false;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetBacklogVisible => {
                let vis = self.pop_bool()?;
                let win_id = self.pop_int()?.max(0) as usize;
                // SC 128 实证为重绘/恢复指定消息窗口（_SB_BACKLOGMODE 退出时传主消息窗 ID=1, true），
                // 仅当目标窗口确为 Backlog 窗且正处于模态期时才联动 backlog.visible，严禁退出后误把 Backlog 重新打开
                if win_id == self.stage.backlog.window_id
                    && matches!(self.yield_state, VmYield::BacklogModal)
                {
                    self.stage.backlog.visible = vis;
                    self.stage.dirty.backlog = true;
                } else {
                    self.stage.dirty.messages = true;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ClearBacklog => {
                let _win_id = self.pop_int()?;
                self.stage.backlog.clear();
                self.stage.dirty.backlog = true;
                self.finish_sync_syscall(StackValue::int(0));
            }

            // ---------- 3.6 存读档、配置绑定与字符串工具 ----------
            SyscallId::BindScreenModeVar => {
                let com_ref = self.pop_raw()?;
                self.bound.screen_mode_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindEffectEnableVar => {
                let com_ref = self.pop_raw()?;
                self.bound.effect_enable_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindInstantMsgVar => {
                let com_ref = self.pop_raw()?;
                self.bound.instant_msg_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindChannelVolVar => {
                let com_ref = self.pop_raw()?;
                let ch = self.pop_int()? as usize;
                if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
                    chan.vol_com_idx = Some(com_ref.val.max(0) as usize);
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ApplyScreenMode => {
                let raw = self
                    .memory
                    .common_int
                    .get(self.bound.screen_mode_com)
                    .copied()
                    .unwrap_or(0);
                let mode = DisplayMode::from_com3(raw);
                self.ios_options.display_mode = mode;
                self.stage.dirty.display_mode = true;
                self.stage.events.push(VmEvent::DisplayModeChanged(mode));
                let _ = self.persist_global_json();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindSkipModeVar => {
                let com_ref = self.pop_raw()?;
                self.bound.skip_mode_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::InitSaveSystem => {
                // 记录标题基线（INIT 在 SC 91 后紧接着 LoadSNX('_title000')）
                self.title_snapshot = Some(TitleResetSnapshot {
                    title_script: "_title000".to_string(),
                    main_layers: self.stage.main_stage.layers.clone(),
                    main_masks: self.stage.main_stage.masks.clone(),
                });
                let _ = self.persist_global_json();
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::ReturnToTitleCleanup => {
                self.return_to_title_internal()?;
            }
            SyscallId::SetSaveThumbSize => {
                let h = self.pop_int()?;
                let w = self.pop_int()?;
                self.stage.save_thumb_size = (w, h);
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SaveGame => {
                let slot = self.pop_int()?.clamp(0, (MAX_SAVE_SLOTS - 1) as i32) as usize;
                let data = self.capture_save_slot(slot);
                if let Some(store) = &self.save_store {
                    store.save_slot(&data)?;
                }
                self.persist_global_json()?;
                self.stage
                    .events
                    .push(VmEvent::SaveCompleted { slot_index: slot });
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::LoadGame => {
                let slot = self.pop_int()?.clamp(0, (MAX_SAVE_SLOTS - 1) as i32) as usize;
                if let Some(store) = &self.save_store {
                    let data = store.load_slot(slot)?;
                    self.restore_save_slot(&data)?;
                } else {
                    self.finish_sync_syscall(StackValue::int(0));
                }
            }
            SyscallId::CreateSaveLoadMap => {
                self.handle_sc97_create_saveload_map()?;
            }
            SyscallId::ClearSaveLoadMap => {
                self.stage.active_stage_mut().save_load_map = None;
                self.stage.dirty.save_load_map = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::WaitSaveLoadMap => {
                let allow_rclick = self.pop_bool()?;
                let out_ref = self.pop_raw()?;
                self.stage.skip_active = false;
                self.stage.auto_active = false;
                self.yield_state = VmYield::WaitSaveLoadMap(PendingMapWait {
                    out_var_idx: out_ref.val.max(0) as usize,
                    allow_rclick,
                });
            }
            SyscallId::RefreshSaveSlotUi => {
                // (idx, is_slot, x, y, sx, sy, w, h, slot_idx, enabled)
                let enabled = self.pop_bool()?;
                let slot_index = self.pop_int()?;
                let h = self.pop_int()?;
                let w = self.pop_int()?;
                let sy = self.pop_int()?;
                let sx = self.pop_int()?;
                let y = self.pop_int()?;
                let x = self.pop_int()?;
                let is_slot = self.pop_bool()?;
                let idx = self.pop_int()? as usize;
                if let Some(sl) = self.stage.active_stage_mut().save_load_map.as_mut() {
                    if let Some(item) = sl.items.get_mut(idx) {
                        item.is_slot = is_slot;
                        item.x = x;
                        item.y = y;
                        item.sx = sx;
                        item.sy = sy;
                        item.w = w;
                        item.h = h;
                        item.slot_index = slot_index;
                        item.enabled = enabled;
                    }
                }
                self.stage.dirty.save_load_map = true;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindRClickConfigVar => {
                let com_ref = self.pop_raw()?;
                self.bound.rclick_config_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::GetRand => {
                let out_ref = self.pop_raw()?;
                let max = self.pop_int()?;
                let val = if max <= 0 {
                    0
                } else {
                    (self.next_rand_u64() % (max as u64)) as i32
                };
                if let Some(slot) = self.memory.vars_int.get_mut(out_ref.val.max(0) as usize) {
                    *slot = val;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SaveCommonData => {
                self.persist_global_json()?;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::StrSub => {
                let dst_ref = self.pop_raw()?;
                let src_val = self.pop_raw()?;
                let len = self.pop_int()?.max(0) as usize;
                let pos = self.pop_int()?;
                let from_end = self.pop_bool()?;
                let src_raw = self.resolve_interpolated_raw_bytes(src_val)?;
                let sliced = sjis_substr(&src_raw, from_end, pos, len);
                if let Some(slot) = self.memory.vars_str.get_mut(dst_ref.val.max(0) as usize) {
                    *slot = sliced;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::StrCat => {
                let dst_ref = self.pop_raw()?;
                let b_val = self.pop_raw()?;
                let a_val = self.pop_raw()?;
                let mut combined = self.resolve_interpolated_raw_bytes(a_val)?;
                let b_bytes = self.resolve_interpolated_raw_bytes(b_val)?;
                combined.extend_from_slice(&b_bytes);
                if let Some(slot) = self.memory.vars_str.get_mut(dst_ref.val.max(0) as usize) {
                    *slot = combined;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindAutoSpeedVar => {
                let com_ref = self.pop_raw()?;
                self.bound.auto_speed_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::IntToStr => {
                let pad_val = self.pop_raw()?;
                let width = self.pop_int()?.max(0) as usize;
                let fullwidth = self.pop_bool()?;
                let dst_ref = self.pop_raw()?;
                let num = self.pop_int()?;
                let pad_bytes = self.resolve_interpolated_raw_bytes(pad_val)?;
                let pad_ch = pad_bytes.first().copied().unwrap_or(b'0') as char;
                let formatted = format_int_to_sjis_bytes(num, fullwidth, width, pad_ch);
                if let Some(slot) = self.memory.vars_str.get_mut(dst_ref.val.max(0) as usize) {
                    *slot = formatted;
                }
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::SetSaveThumbMode => {
                self.stage.save_thumb_mode = self.pop_internal_str()?;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindVoiceStopVar => {
                let com_ref = self.pop_raw()?;
                self.bound.voice_stop_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindCutInVar => {
                let com_ref = self.pop_raw()?;
                self.bound.cut_in_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
            SyscallId::BindExtraFlagVar => {
                let com_ref = self.pop_raw()?;
                self.bound.extra_flag_com = com_ref.val.max(0) as usize;
                self.finish_sync_syscall(StackValue::int(0));
            }
        }
        Ok(())
    }

    // ==================== 复杂可变参 Syscall 专职处理 ====================

    /// `SC 26 (GraphicEffect)`：完整覆盖全作实证的 3 种模式 (`mode = 1, 3, 4`)。
    fn handle_sc26_graphic_effect(&mut self) -> LcseResult<()> {
        let mode = self.pop_int()?;
        let effect_enabled = self
            .memory
            .common_int
            .get(self.bound.effect_enable_com)
            .copied()
            .unwrap_or(1)
            != 0;

        match mode {
            1 => {
                // (-1, 1): 立即合成刷屏
                let _arg = self.pop_int()?;
                self.stage.dirty.layers = true;
                self.stage
                    .events
                    .push(VmEvent::GraphicEffect(GraphicEffectKind::ImmediateFlush));
                self.finish_sync_syscall(StackValue::int(0));
            }
            3 => {
                // (0, speed, flag, 3): 全屏 Crossfade
                let wait_flag = self.pop_bool()?;
                let speed = self.pop_int()?.max(1);
                let _reserved = self.pop_int()?;
                let kind = GraphicEffectKind::Crossfade { speed, wait_flag };
                self.stage.dirty.layers = true;
                self.stage.events.push(VmEvent::GraphicEffect(kind.clone()));
                if !effect_enabled || self.stage.skip_active {
                    self.finish_sync_syscall(StackValue::int(0));
                } else {
                    // 换算近似时长：255 / speed 帧 × 16ms
                    let frames = (255 / speed).max(1) as u32;
                    let duration_ms = frames.saturating_mul(16).min(1500);
                    self.yield_state = VmYield::GraphicEffect {
                        kind,
                        duration_ms,
                        elapsed_ms: 0,
                    };
                }
            }
            4 => {
                // (1, speed, mask_layer, flag, 4): 规则图渐变过渡
                let wait_flag = self.pop_bool()?;
                let mask_layer = self.pop_int()?.max(0) as usize;
                let speed = self.pop_int()?.max(1);
                let _reserved = self.pop_int()?;
                let kind = GraphicEffectKind::RuleMaskFade {
                    speed,
                    mask_layer,
                    wait_flag,
                };
                self.stage.dirty.layers = true;
                self.stage.events.push(VmEvent::GraphicEffect(kind.clone()));
                if !effect_enabled || self.stage.skip_active {
                    self.finish_sync_syscall(StackValue::int(0));
                } else {
                    let frames = (255 / speed).max(1) as u32;
                    let duration_ms = frames.saturating_mul(16).min(1500);
                    self.yield_state = VmYield::GraphicEffect {
                        kind,
                        duration_ms,
                        elapsed_ms: 0,
                    };
                }
            }
            other => {
                return Err(self.runtime_err(format!("未知 SC 26 GraphicEffect 模式: {other}")));
            }
        }
        Ok(())
    }

    /// `SC 44 (DrawMessage)`：覆盖无语音 (4 参, `mode=2`)、单语音 (5 参, `mode=3`) 与带角色独立音量语音 (6 参, `mode=4`)。
    fn handle_sc44_draw_message(&mut self) -> LcseResult<()> {
        let msg_id = self.pop_int()?.max(0) as usize;
        let mode = self.pop_int()?;
        let text_val = self.pop_raw()?;

        let (voice_name, voice_char_com_idx) = match mode {
            2 => (None, None),
            3 => {
                let v = self.pop_internal_str()?;
                (if v.is_empty() { None } else { Some(v) }, None)
            }
            4 => {
                let v = self.pop_internal_str()?;
                let com_ref = self.pop_raw()?;
                let idx = if com_ref.tag == 9 {
                    Some(com_ref.val.max(0) as usize)
                } else {
                    None
                };
                (if v.is_empty() { None } else { Some(v) }, idx)
            }
            other => {
                return Err(self.runtime_err(format!("未知 SC 44 DrawMessage 模式: {other}")));
            }
        };
        let win_id = self.pop_int()?.max(0) as usize;
        let decoded_text = self.resolve_display_str(text_val)?;
        let already_read = self
            .memory
            .common_bool
            .get(msg_id)
            .copied()
            .unwrap_or(false);
        let tokens = TextDecoder::tokenize_message(&decoded_text);

        // 处理语音停止时机（COM[23]：0=下一句停止, 1=下一语音停止）
        let voice_stop_on_next_voice = self
            .memory
            .common_int
            .get(self.bound.voice_stop_com)
            .copied()
            .unwrap_or(0)
            != 0;
        let voice_ch = self
            .stage
            .msg_windows
            .get(win_id)
            .map(|w| w.voice_channel)
            .unwrap_or(-1);

        let skip_all_now = self
            .memory
            .common_int
            .get(self.bound.skip_mode_com)
            .copied()
            .unwrap_or(0)
            != 0;
        let suppress_voice_for_skip = self.stage.skip_active && (skip_all_now || already_read);

        if voice_ch >= 0 {
            let vch = voice_ch as usize;
            if let Some(ref vname) = voice_name {
                // 新语音到来：先停旧语音；快进态下抑音防 8 句/秒高频启停爆音，仅保留 last_voice_name 供手动重播
                if self.stage.audio_channels.get(vch).is_some_and(|c| c.playing) {
                    self.stage.audio_channels[vch].playing = false;
                    self.stage.events.push(VmEvent::StopAudio { channel: vch });
                }
                if !suppress_voice_for_skip {
                    self.stage.trigger_voice_playback(
                        vch,
                        vname,
                        voice_char_com_idx,
                        &self.memory.common_int,
                    );
                }
                if let Some(win) = self.stage.msg_windows.get_mut(win_id) {
                    win.last_voice_name = Some(vname.clone());
                    win.last_voice_char_com_idx = voice_char_com_idx;
                }
            } else if !voice_stop_on_next_voice {
                // COM[23] == 0：无语音新句到来时停止上一句语音（忽略纯清屏 "\x03"）
                let is_pure_clear = tokens.len() == 1 && tokens[0] == MessageToken::ClearWindow;
                if !is_pure_clear
                    && self.stage.audio_channels.get(vch).is_some_and(|c| c.playing)
                {
                    self.stage.audio_channels[vch].playing = false;
                    self.stage.events.push(VmEvent::StopAudio { channel: vch });
                }
            }
        }

        // 触发 DrawMessage 时即刻更新当前句存档摘要，彻底消除停在当前句存盘时摘要滞后一句的问题
        if self
            .stage
            .msg_windows
            .get(win_id)
            .is_some_and(|w| w.log_enabled)
        {
            let summary = TextDecoder::plain_summary(&decoded_text);
            if !summary.is_empty() {
                self.last_summary_text = summary;
                self.last_message_win = win_id;
                self.last_message_raw_decoded = decoded_text.clone();
            }
        }

        self.yield_state = VmYield::Message(PendingMessage {
            win_id,
            msg_id,
            already_read,
            tokens,
            token_index: 0,
            char_index: 0,
            elapsed_ms: 0,
            auto_wait_elapsed_ms: 0,
            skip_wait_elapsed_ms: 0,
            waiting_click: false,
            voice_name,
            voice_char_com_idx,
            full_decoded_text: decoded_text,
        });
        // 立刻推进 0ms 以处理诸如 INIT 末尾的纯 `\x03` 清屏消息（单步立刻完成不卡挂）
        self.advance_message_async(0);
        Ok(())
    }

    /// `SC 68 (CreateClickableMap)`：`total_args = 5 + 7 * N`，精确按 LIFO 弹出全部项与 5 个头参。
    fn handle_sc68_create_clickable_map(&mut self) -> LcseResult<()> {
        let total_args = self.pop_int()?;
        if total_args < 12 {
            return Err(self.runtime_err(format!("SC 68 total_args 过小: {total_args}")));
        }
        let n_items = ((total_args - 5) / 7) as usize;
        let mut items = vec![
            ClickableItem {
                x: 0,
                y: 0,
                sx: 0,
                sy: 0,
                w: 0,
                h: 0,
                enabled: false,
            };
            n_items
        ];
        // LIFO 逆序弹出最后一项到第 0 项
        for i in (0..n_items).rev() {
            let enabled = self.pop_bool()?;
            let h = self.pop_int()?;
            let w = self.pop_int()?;
            let sy = self.pop_int()?;
            let sx = self.pop_int()?;
            let y = self.pop_int()?;
            let x = self.pop_int()?;
            items[i] = ClickableItem {
                x,
                y,
                sx,
                sy,
                w,
                h,
                enabled,
            };
        }
        // 逆序弹出 5 个头部参数
        let click_se_name = self.pop_internal_str()?;
        let click_se_ch = self.pop_int()?;
        let hover_se_name = self.pop_internal_str()?;
        let hover_se_ch = self.pop_int()?;
        let chip_layer = self.pop_int()?;

        self.stage.active_stage_mut().clickable_map = Some(ClickableMap {
            chip_layer,
            hover_se_ch,
            hover_se_name,
            click_se_ch,
            click_se_name,
            items,
            hovered_index: None,
        });
        self.stage.dirty.clickable_map = true;
        self.finish_sync_syscall(StackValue::int(0));
        Ok(())
    }

    /// `SC 97 (CreateSaveLoadMap)`：`total_args = 11 + 9 * N`（实证 `209 = 11 + 9*22`）。
    fn handle_sc97_create_saveload_map(&mut self) -> LcseResult<()> {
        let total_args = self.pop_int()?;
        if total_args < 19 {
            return Err(self.runtime_err(format!("SC 97 total_args 过小: {total_args}")));
        }
        let n_items = ((total_args - 10) / 9) as usize;
        let mut items = vec![
            SaveLoadItem {
                is_slot: false,
                x: 0,
                y: 0,
                sx: 0,
                sy: 0,
                w: 0,
                h: 0,
                slot_index: -1,
                enabled: false,
            };
            n_items
        ];
        for i in (0..n_items).rev() {
            let enabled = self.pop_bool()?;
            let slot_index = self.pop_int()?;
            let h = self.pop_int()?;
            let w = self.pop_int()?;
            let sy = self.pop_int()?;
            let sx = self.pop_int()?;
            let y = self.pop_int()?;
            let x = self.pop_int()?;
            let is_slot = self.pop_bool()?;
            items[i] = SaveLoadItem {
                is_slot,
                x,
                y,
                sx,
                sy,
                w,
                h,
                slot_index,
                enabled,
            };
        }
        // 弹出剩余头部参数（实证共 11 个：win_id, is_save, hover_ch, hover_se, click_ch, click_se, chip_layer, f1, f2, ox, oy）
        let remaining = (total_args as usize).saturating_sub(n_items * 9);
        let mut head_vals = Vec::with_capacity(remaining);
        for _ in 0..remaining {
            head_vals.push(self.pop_raw()?);
        }
        head_vals.reverse();

        let win_id = head_vals
            .first()
            .and_then(|&v| self.resolve_value_int(v).ok())
            .unwrap_or(4)
            .max(0) as usize;
        let is_save_mode = head_vals
            .get(1)
            .and_then(|&v| self.resolve_value_bool(v).ok())
            .unwrap_or(false);
        let hover_se_ch = head_vals
            .get(2)
            .and_then(|&v| self.resolve_value_int(v).ok())
            .unwrap_or(-1);
        let hover_se_name = head_vals
            .get(3)
            .and_then(|&v| self.resolve_internal_str(v).ok())
            .unwrap_or_default();
        let click_se_ch = head_vals
            .get(4)
            .and_then(|&v| self.resolve_value_int(v).ok())
            .unwrap_or(-1);
        let click_se_name = head_vals
            .get(5)
            .and_then(|&v| self.resolve_internal_str(v).ok())
            .unwrap_or_default();
        let chip_layer = head_vals
            .get(6)
            .and_then(|&v| self.resolve_value_int(v).ok())
            .unwrap_or(12);

        self.stage.active_stage_mut().save_load_map = Some(SaveLoadMap {
            win_id,
            is_save_mode,
            hover_se_ch,
            hover_se_name,
            click_se_ch,
            click_se_name,
            chip_layer,
            items,
            hovered_index: None,
        });
        self.stage.dirty.save_load_map = true;
        self.finish_sync_syscall(StackValue::int(0));
        Ok(())
    }

    // ==================== 上下文切换与通用辅助 ====================

    fn enter_rclick_menu_internal(&mut self) -> LcseResult<()> {
        let interrupted_msg = matches!(self.yield_state, VmYield::Message(_));
        let (return_pc, suspended_yield, push_return_val) = if interrupted_msg {
            let suspended = std::mem::replace(&mut self.yield_state, VmYield::Running);
            (self.pc, Some(suspended), false)
        } else {
            // 如果由 SC 102 指令调用，返回时压栈返回值供父脚本 POP 消费
            (self.pc + 1, None, true)
        };
        let saved_rclick = self.stage.rclick_enabled;
        let saved_btns = self.snapshot_sys_buttons();
        self.call_stack.push(CallFrame {
            script_name: self.current_script.name.clone(),
            return_pc,
            is_rclick_frame: true,
            suspended_yield,
            resume_stmt_pc: self.stmt_start_pc,
            push_return_val,
            saved_rclick_enabled: Some(saved_rclick),
            saved_sys_buttons: Some(saved_btns),
        });
        self.stage.in_rclick_menu = true;
        self.stage.rclick_stage = StageContext::default();
        self.stage.skip_active = false;
        self.stage.auto_active = false;
        self.current_script = self.load_script_cached("RCLICK")?;
        self.pc = 0;
        self.stmt_start_pc = 0;
        self.yield_state = VmYield::Running;
        self.stage.dirty.mark_all();
        Ok(())
    }

    fn leave_rclick_menu_internal(&mut self) {
        self.stage.in_rclick_menu = false;
        self.stage.rclick_stage = StageContext::default();
        self.stage.dirty.mark_all();
        let _ = self.persist_global_json();
    }

    fn return_to_title_internal(&mut self) -> LcseResult<()> {
        self.stage.in_rclick_menu = false;
        self.stage.rclick_stage = StageContext::default();
        self.stage.main_stage.clickable_map = None;
        self.stage.main_stage.save_load_map = None;
        self.stage.backlog.visible = false;
        self.stage.message_box_hidden = false;
        self.stage.skip_active = false;
        self.stage.auto_active = false;
        self.stage.sys_btn_hovered_id = None;

        for ch in 0..self.stage.audio_channels.len() {
            if self.stage.audio_channels[ch].playing {
                self.stage.audio_channels[ch].playing = false;
                self.stage.events.push(VmEvent::StopAudio { channel: ch });
            }
        }
        for win in &mut self.stage.msg_windows {
            win.visible_text.clear();
            win.waiting_click = false;
        }

        let target_script = if let Some(snap) = &self.title_snapshot {
            self.stage.main_stage.layers = snap.main_layers.clone();
            self.stage.main_stage.masks = snap.main_masks.clone();
            snap.title_script.clone()
        } else {
            "_title000".to_string()
        };

        self.call_stack.clear();
        self.stack.clear();
        self.current_script = self.load_script_cached(&target_script)?;
        self.pc = 0;
        self.stmt_start_pc = 0;
        self.yield_state = VmYield::Running;
        self.stage.dirty.mark_all();
        self.stage.events.push(VmEvent::ReturnedToTitle);
        Ok(())
    }

    fn play_audio_channel(&mut self, ch: usize, name: &str, looping: bool) {
        let vol_raw = self
            .stage
            .audio_channels
            .get(ch)
            .and_then(|c| c.vol_com_idx)
            .and_then(|idx| self.memory.common_int.get(idx).copied())
            .unwrap_or(100);
        let pan_raw = self
            .stage
            .audio_channels
            .get(ch)
            .and_then(|c| c.pan_com_idx)
            .and_then(|idx| self.memory.common_int.get(idx).copied())
            .unwrap_or(0);
        let volume_db = directsound_vol_to_db(vol_raw);
        let pan = pan_to_balance(pan_raw);

        let (external_stream, bus) = if let Some(chan) = self.stage.audio_channels.get_mut(ch) {
            chan.sound_name = Some(name.to_string());
            chan.looping = looping;
            chan.playing = true;
            chan.current_db = volume_db;
            chan.current_pan = pan;
            (chan.external_stream, chan.bus)
        } else {
            (ch == 0, AudioBus::from_channel(ch))
        };

        self.stage.dirty.audio = true;
        self.stage.events.push(VmEvent::PlayAudio {
            channel: ch,
            bus,
            name: name.to_string(),
            looping,
            external_stream,
            volume_db,
            pan,
        });
    }

    #[inline]
    fn finish_sync_syscall(&mut self, ret: StackValue) {
        self.pc += 1;
        self.stack.push(ret);
    }

    #[inline]
    fn finish_async_syscall(&mut self, ret: StackValue) {
        self.pc += 1;
        self.stack.push(ret);
        self.yield_state = VmYield::Running;
    }

    fn load_script_cached(&mut self, name: &str) -> LcseResult<Arc<SnxScript>> {
        let key = normalize_asset_key(name);
        if let Some(hit) = self.script_cache.get(&key) {
            return Ok(Arc::clone(hit));
        }
        let script = load_script_from_vfs(&self.vfs, name)?;
        self.script_cache.insert(key, Arc::clone(&script));
        Ok(script)
    }

    fn pop_raw(&mut self) -> LcseResult<StackValue> {
        self.stack
            .pop()
            .ok_or_else(|| self.runtime_err("VM 值栈下溢"))
    }

    fn pop_int(&mut self) -> LcseResult<i32> {
        let v = self.pop_raw()?;
        self.resolve_value_int(v)
    }

    fn pop_bool(&mut self) -> LcseResult<bool> {
        let v = self.pop_raw()?;
        self.resolve_value_bool(v)
    }

    fn pop_int_or_bool(&mut self) -> LcseResult<i32> {
        let v = self.pop_raw()?;
        self.resolve_value_int(v)
    }

    fn resolve_value_int(&self, v: StackValue) -> LcseResult<i32> {
        match v.tag {
            0 | 1 => Ok(v.val),
            3 => Ok(self
                .memory
                .vars_int
                .get(v.val.max(0) as usize)
                .copied()
                .unwrap_or(0)),
            4 => Ok(self
                .memory
                .vars_bool
                .get(v.val.max(0) as usize)
                .copied()
                .unwrap_or(false) as i32),
            6 => Ok(self
                .memory
                .const_int
                .get(v.val.max(0) as usize)
                .copied()
                .unwrap_or(0)),
            7 => Ok(self
                .memory
                .const_bool
                .get(v.val.max(0) as usize)
                .copied()
                .unwrap_or(false) as i32),
            9 => Ok(self.read_common_int_effective(v.val.max(0) as usize)),
            other => Err(self.runtime_err(format!("无法将 tag={other} 解析为整数"))),
        }
    }

    fn resolve_value_bool(&self, v: StackValue) -> LcseResult<bool> {
        Ok(self.resolve_value_int(v)? != 0)
    }

    fn resolve_raw_str_bytes(&self, v: StackValue) -> LcseResult<Vec<u8>> {
        match v.tag {
            2 => Ok(self
                .current_script
                .get_pool_str_raw(v.val.max(0) as usize)?
                .to_vec()),
            5 => Ok(self
                .memory
                .vars_str
                .get(v.val.max(0) as usize)
                .cloned()
                .unwrap_or_default()),
            8 => Ok(self
                .memory
                .const_str
                .get(v.val.max(0) as usize)
                .cloned()
                .unwrap_or_default()),
            other => Err(self.runtime_err(format!("无法将 tag={other} 解析为字符串"))),
        }
    }

    fn resolve_interpolated_raw_bytes(&self, v: StackValue) -> LcseResult<Vec<u8>> {
        let raw = self.resolve_raw_str_bytes(v)?;
        Ok(self.text_decoder.interpolate_raw(&raw, &self.memory))
    }

    fn resolve_internal_str(&self, v: StackValue) -> LcseResult<String> {
        let expanded = self.resolve_interpolated_raw_bytes(v)?;
        Ok(self.text_decoder.decode_cp932_raw(&expanded))
    }

    fn resolve_display_str(&self, v: StackValue) -> LcseResult<String> {
        let raw = self.resolve_raw_str_bytes(v)?;
        Ok(self.text_decoder.decode_with_vars(&raw, &self.memory))
    }

    fn pop_internal_str(&mut self) -> LcseResult<String> {
        let v = self.pop_raw()?;
        self.resolve_internal_str(v)
    }

    fn pop_display_str(&mut self) -> LcseResult<String> {
        let v = self.pop_raw()?;
        self.resolve_display_str(v)
    }

    fn next_rand_u64(&mut self) -> u64 {
        // xorshift64* 确定性 PRNG
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn runtime_err(&self, detail: impl Into<String>) -> LcseError {
        LcseError::VmRuntime {
            script: format!("{}(line {})", self.current_script.name, self.last_line),
            pc: self.pc,
            detail: detail.into(),
        }
    }
}

fn load_script_from_vfs(vfs: &GameVfs, name: &str) -> LcseResult<Arc<SnxScript>> {
    let enc = vfs.get_snx_encrypted(name)?;
    let script = SnxScript::parse_encrypted(name, enc)?;
    Ok(Arc::new(script))
}

/// 按 Shift-JIS 字符边界执行 1-based 截取（严格对齐 `SC 115` `0x44afd0`）。
fn sjis_substr(raw: &[u8], from_end: bool, pos_1based: i32, len: usize) -> Vec<u8> {
    // 拆分出每个 Shift-JIS 字符的起止字节区间
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b == 0 {
            break;
        }
        if ((0x81..=0x9F).contains(&b) || (0xE0..=0xFC).contains(&b)) && i + 1 < raw.len() {
            spans.push((i, i + 2));
            i += 2;
        } else {
            spans.push((i, i + 1));
            i += 1;
        }
    }
    if spans.is_empty() || len == 0 {
        return Vec::new();
    }
    let start_idx = if from_end {
        let offset = (pos_1based.max(1) as usize).saturating_sub(1);
        spans.len().saturating_sub(offset + len)
    } else {
        (pos_1based.max(1) as usize).saturating_sub(1)
    };
    if start_idx >= spans.len() {
        return Vec::new();
    }
    let end_idx = (start_idx + len).min(spans.len());
    let byte_start = spans[start_idx].0;
    let byte_end = spans[end_idx - 1].1;
    raw[byte_start..byte_end].to_vec()
}

/// 整数定宽格式化为 Shift-JIS 字节流（对齐 `SC 123` `0x44bed0`）。
fn format_int_to_sjis_bytes(num: i32, fullwidth: bool, width: usize, pad_ch: char) -> Vec<u8> {
    let mut s = num.to_string();
    while s.len() < width {
        s.insert(0, pad_ch);
    }
    if !fullwidth {
        return s.into_bytes();
    }
    let mut out = Vec::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_digit() {
            out.push(0x82);
            out.push(0x4F + (b - b'0'));
        } else if b == b'-' {
            out.extend_from_slice(&[0x81, 0x7C]);
        } else {
            out.push(b);
        }
    }
    out
}
