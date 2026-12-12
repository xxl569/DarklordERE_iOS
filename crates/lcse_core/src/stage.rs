//! 舞台状态、双舞台上下文（主舞台 / RClick 菜单舞台）、17 图层、5 消息窗、11 声道、10 HUD 按钮、
//! ClickableMap / SaveLoadMap 热区、Backlog、脏标记与增量事件流（No Double State 唯一真相源）。

use crate::audio::{directsound_vol_to_db, effective_voice_gain_db, pan_to_balance, AudioBus};
use crate::save::{AudioChannelSnapshot, DisplayMode, LayerSnapshot};

/// 逻辑舞台基准分辨率宽度（4:3 原生 800×600）。
pub const LOGICAL_WIDTH: i32 = 800;
/// 逻辑舞台基准分辨率高度（4:3 原生 800×600）。
pub const LOGICAL_HEIGHT: i32 = 600;

/// 单个图像图层槽位状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerState {
    pub image_name: Option<String>,
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub src_x: i32,
    pub src_y: i32,
    /// `-1` 表示整张原图宽度。
    pub src_w: i32,
    /// `-1` 表示整张原图高度。
    pub src_h: i32,
    /// 绑定的遮罩槽索引；`-1` 表示解绑（使用原图自身 Alpha）。
    pub mask_slot: i32,
    /// 是否随消息框隐藏（`SC 61`）。
    pub hide_with_msg: bool,
}

impl Default for LayerState {
    fn default() -> Self {
        Self {
            image_name: None,
            visible: false,
            x: 0,
            y: 0,
            src_x: 0,
            src_y: 0,
            src_w: -1,
            src_h: -1,
            mask_slot: -1,
            hide_with_msg: false,
        }
    }
}

impl LayerState {
    pub fn to_snapshot(&self) -> LayerSnapshot {
        LayerSnapshot {
            image_name: self.image_name.clone(),
            visible: self.visible,
            x: self.x,
            y: self.y,
            src_x: self.src_x,
            src_y: self.src_y,
            src_w: self.src_w,
            src_h: self.src_h,
            mask_slot: self.mask_slot,
            hide_with_msg: self.hide_with_msg,
        }
    }

    pub fn from_snapshot(s: &LayerSnapshot) -> Self {
        Self {
            image_name: s.image_name.clone(),
            visible: s.visible,
            x: s.x,
            y: s.y,
            src_x: s.src_x,
            src_y: s.src_y,
            src_w: s.src_w,
            src_h: s.src_h,
            mask_slot: s.mask_slot,
            hide_with_msg: s.hide_with_msg,
        }
    }
}

/// 单个独立遮罩槽位状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaskSlotState {
    pub image_name: Option<String>,
}

/// 通用 ClickableMap 单项热区（`SC 68` / `SC 71`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClickableItem {
    pub x: i32,
    pub y: i32,
    pub sx: i32,
    pub sy: i32,
    pub w: i32,
    pub h: i32,
    pub enabled: bool,
}

impl ClickableItem {
    /// 判断 `800×600` 逻辑坐标点是否命中本热区。
    #[inline]
    pub fn hit_test(&self, px: i32, py: i32) -> bool {
        self.enabled
            && self.w > 0
            && self.h > 0
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }
}

/// 通用热区映射集合（驱动标题、选项、`RCLICK`、`_COMVO`、CG/回想/音乐/编辑界面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClickableMap {
    pub chip_layer: i32,
    pub hover_se_ch: i32,
    pub hover_se_name: String,
    pub click_se_ch: i32,
    pub click_se_name: String,
    pub items: Vec<ClickableItem>,
    pub hovered_index: Option<usize>,
}

impl ClickableMap {
    /// 逻辑坐标命中查询，返回第一个启用的命中项索引。
    pub fn hit_test(&self, px: i32, py: i32) -> Option<usize> {
        self.items.iter().position(|item| item.hit_test(px, py))
    }
}

/// Save/Load 专用可点击槽位单项（`SC 97` / `SC 100`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveLoadItem {
    /// `true` 表示存档槽位项，`false` 表示切页/返回/退出等辅助按钮。
    pub is_slot: bool,
    pub x: i32,
    pub y: i32,
    pub sx: i32,
    pub sy: i32,
    pub w: i32,
    pub h: i32,
    /// 对应的全局槽位号（`0..89`）；非槽位按钮为 `-1`。
    pub slot_index: i32,
    pub enabled: bool,
}

impl SaveLoadItem {
    #[inline]
    pub fn hit_test(&self, px: i32, py: i32) -> bool {
        self.enabled
            && self.w > 0
            && self.h > 0
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }
}

/// Save/Load 专用热区页（`SC 97` / `SC 98` / `SC 99` / `SC 100`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveLoadMap {
    pub win_id: usize,
    pub is_save_mode: bool,
    pub hover_se_ch: i32,
    pub hover_se_name: String,
    pub click_se_ch: i32,
    pub click_se_name: String,
    pub chip_layer: i32,
    pub items: Vec<SaveLoadItem>,
    pub hovered_index: Option<usize>,
}

impl SaveLoadMap {
    pub fn hit_test(&self, px: i32, py: i32) -> Option<usize> {
        self.items.iter().position(|item| item.hit_test(px, py))
    }
}

/// 单个舞台上下文（主舞台或 RClick 子菜单独立舞台）。
#[derive(Debug, Clone, Default)]
pub struct StageContext {
    pub layers: Vec<LayerState>,
    pub masks: Vec<MaskSlotState>,
    pub clickable_map: Option<ClickableMap>,
    pub save_load_map: Option<SaveLoadMap>,
}

/// 消息窗口配置与当前文本状态（`SC 29..44`, `SC 52`, `SC 75`）。
#[derive(Debug, Clone)]
pub struct MsgWindowState {
    pub font_face: String,
    pub font_size: i32,
    pub font_weight: i32,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub shadow: bool,
    pub outline: bool,
    pub anti_alias: bool,
    pub color: (u8, u8, u8),
    pub shadow_color: (u8, u8, u8),
    pub shadow_offset: (i32, i32),
    pub rect: (i32, i32, i32, i32),
    pub inner_rect: (i32, i32, i32, i32),
    pub line_space: i32,
    pub char_space: (i32, i32),
    pub word_wrap: bool,
    pub kinsoku: bool,
    pub log_enabled: bool,
    pub speed_ms: i32,
    pub voice_channel: i32,
    /// 当前窗口可见文本（不含控制码，换行用 `\n` 表示）。
    pub visible_text: String,
    /// 当前是否处于等待点击翻页标记（`\x02`）。
    pub waiting_click: bool,
    /// 最近一句关联的语音资源名（用于 `SC 112 ReplayVoice`）。
    pub last_voice_name: Option<String>,
    /// 最近一句关联的角色独立音量 `COM` 索引（`26..=32`）。
    pub last_voice_char_com_idx: Option<usize>,
}

impl Default for MsgWindowState {
    fn default() -> Self {
        Self {
            font_face: "WenQuanYi Micro Hei".to_string(),
            font_size: 24,
            font_weight: 500,
            italic: false,
            underline: false,
            strikeout: false,
            shadow: true,
            outline: false,
            anti_alias: true,
            color: (255, 255, 255),
            shadow_color: (0, 0, 0),
            shadow_offset: (1, 1),
            rect: (0, 0, LOGICAL_WIDTH, LOGICAL_HEIGHT),
            inner_rect: (0, 0, LOGICAL_WIDTH, LOGICAL_HEIGHT),
            line_space: 0,
            char_space: (0, 0),
            word_wrap: true,
            kinsoku: true,
            log_enabled: false,
            speed_ms: 40,
            voice_channel: -1,
            visible_text: String::new(),
            waiting_click: false,
            last_voice_name: None,
            last_voice_char_com_idx: None,
        }
    }
}

/// 11 声道音频运行时状态。
#[derive(Debug, Clone)]
pub struct AudioChannelState {
    pub channel_id: usize,
    pub bus: AudioBus,
    pub pack_id: i32,
    pub external_stream: bool,
    pub sound_name: Option<String>,
    pub looping: bool,
    pub playing: bool,
    /// 绑定的 `common_int` 音量索引（默认 `8 + ch`）。
    pub vol_com_idx: Option<usize>,
    /// 绑定的 `common_int` 声像索引（默认 `63 + ch`）。
    pub pan_com_idx: Option<usize>,
    /// 当前已应用的 dB 增益。
    pub current_db: f32,
    /// 当前已应用的立体声平衡 `[-1.0..1.0]`。
    pub current_pan: f32,
}

impl AudioChannelState {
    pub fn new(channel_id: usize) -> Self {
        Self {
            channel_id,
            bus: AudioBus::from_channel(channel_id),
            pack_id: -1,
            external_stream: false,
            sound_name: None,
            looping: false,
            playing: false,
            vol_com_idx: None,
            pan_com_idx: None,
            current_db: 0.0,
            current_pan: 0.0,
        }
    }

    pub fn to_snapshot(&self) -> AudioChannelSnapshot {
        AudioChannelSnapshot {
            sound_name: self.sound_name.clone(),
            looping: self.looping,
            playing: self.playing,
            external_stream: self.external_stream,
            pack_id: self.pack_id,
        }
    }
}

/// 常驻 HUD 系统按钮（10 槽 `0..9`，`SC 54..59`）。
#[derive(Debug, Clone, Default)]
pub struct SysButtonState {
    pub id: usize,
    pub visible: bool,
    pub enabled: bool,
    pub x: i32,
    pub y: i32,
    pub sx: i32,
    pub sy: i32,
    pub w: i32,
    pub h: i32,
    pub callback_script: String,
    pub hotkey: i32,
    pub hover_se: (i32, String),
    pub click_se: (i32, String),
}

impl SysButtonState {
    #[inline]
    pub fn hit_test(&self, px: i32, py: i32) -> bool {
        self.visible
            && self.enabled
            && self.w > 0
            && self.h > 0
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }
}

/// Backlog 单条历史对白记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogEntry {
    pub msg_id: usize,
    pub text: String,
    pub voice_name: Option<String>,
    pub voice_char_com_idx: Option<usize>,
}

/// Backlog 履历状态（`SC 80..84`, `SC 86`, `SC 128`, `SC 129`）。
#[derive(Debug, Clone, Default)]
pub struct BacklogState {
    pub window_id: usize,
    pub bg_layer: usize,
    pub voice_icon_layer: usize,
    pub voice_icon_rect: (i32, i32, i32, i32),
    pub scroll_wrap: bool,
    pub visible: bool,
    pub entries: Vec<BacklogEntry>,
    pub scroll_offset: usize,
}

impl BacklogState {
    pub const MAX_ENTRIES: usize = 200;

    pub fn push_entry(&mut self, entry: BacklogEntry) {
        if entry.text.trim().is_empty() {
            return;
        }
        if self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push(entry);
        self.scroll_offset = self.entries.len().saturating_sub(1);
    }

    pub fn scroll_up(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        if self.scroll_offset > 0 {
            self.scroll_offset -= 1;
        } else if self.scroll_wrap {
            self.scroll_offset = self.entries.len() - 1;
        }
    }

    pub fn scroll_down(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        if self.scroll_offset + 1 < self.entries.len() {
            self.scroll_offset += 1;
        } else if self.scroll_wrap {
            self.scroll_offset = 0;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.scroll_offset = 0;
    }
}

/// 图形转场类型（`SC 26` 实证 3 种模式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicEffectKind {
    /// `(-1, 1)`：立即合成刷屏。
    ImmediateFlush,
    /// `(0, speed, flag, 3)`：全屏 Crossfade 淡入淡出。
    Crossfade { speed: i32, wait_flag: bool },
    /// `(1, speed, mask_layer, flag, 4)`：基于规则图（图层 15）的渐变过渡。
    RuleMaskFade {
        speed: i32,
        mask_layer: usize,
        wait_flag: bool,
    },
}

/// 增量脏标记（供 Godot 层按需拉取更新，禁止每帧无脑重传全量数据）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirtyFlags {
    pub layers: bool,
    pub messages: bool,
    pub audio: bool,
    pub sys_buttons: bool,
    pub clickable_map: bool,
    pub save_load_map: bool,
    pub backlog: bool,
    pub display_mode: bool,
    pub message_box_hidden: bool,
}

impl DirtyFlags {
    pub fn mark_all(&mut self) {
        self.layers = true;
        self.messages = true;
        self.audio = true;
        self.sys_buttons = true;
        self.clickable_map = true;
        self.save_load_map = true;
        self.backlog = true;
        self.display_mode = true;
        self.message_box_hidden = true;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn any(&self) -> bool {
        self.layers
            || self.messages
            || self.audio
            || self.sys_buttons
            || self.clickable_map
            || self.save_load_map
            || self.backlog
            || self.display_mode
            || self.message_box_hidden
    }
}

/// VM 推送给宿主表现层的事件（单向数据流）。
#[derive(Debug, Clone, PartialEq)]
pub enum VmEvent {
    WindowTitleChanged(String),
    GraphicEffect(GraphicEffectKind),
    PlayAudio {
        channel: usize,
        bus: AudioBus,
        name: String,
        looping: bool,
        external_stream: bool,
        volume_db: f32,
        pan: f32,
    },
    StopAudio {
        channel: usize,
    },
    FadeOutAudio {
        channel: usize,
        duration_ms: u32,
    },
    UpdateAudioVolume {
        channel: usize,
        volume_db: f32,
    },
    UpdateAudioPan {
        channel: usize,
        pan: f32,
    },
    /// 0 档静音角色语音被跳过（不解码不发声，便于验收日志断言）。
    VoiceSuppressedByZeroVolume {
        voice_name: String,
        char_com_idx: Option<usize>,
    },
    ShowCutIn {
        layer: usize,
        shown: bool,
    },
    DisplayModeChanged(DisplayMode),
    MsgBoxRequested {
        title: String,
        text: String,
        msg_type: i32,
    },
    StartupFullscreenPromptSuppressed,
    OpenExternal {
        target: String,
        wait: bool,
    },
    ReturnedToTitle,
    ExitRedirectedToTitle,
    SaveCompleted {
        slot_index: usize,
    },
    LoadCompleted {
        slot_index: usize,
    },
}

/// 完整舞台与外设状态集合。
#[derive(Debug, Clone)]
pub struct StageState {
    pub window_title: String,
    /// 主剧情舞台（17 图层 / 17 遮罩）。
    pub main_stage: StageContext,
    /// RClick 设置/存读档菜单独立舞台（2 图层 / 2 遮罩）。
    pub rclick_stage: StageContext,
    /// 当前是否处于 RClick 子菜单舞台上下文。
    pub in_rclick_menu: bool,
    /// 5 个消息窗口（`0..4`）。
    pub msg_windows: Vec<MsgWindowState>,
    /// 11 声道音频状态（`0..10`）。
    pub audio_channels: Vec<AudioChannelState>,
    /// 挂载的音频封包名列表（本作 1 个：`SoundPackSEVo`）。
    pub sound_packs: Vec<String>,
    /// 常驻 HUD 按钮集合（10 槽 `0..9`）。
    pub sys_buttons: Vec<SysButtonState>,
    pub sys_btn_layer: usize,
    pub sys_btn_erase_id: usize,
    pub sys_btn_backlog_id: usize,
    /// 当前逻辑鼠标悬停命中的常驻 HUD 按钮索引（`Message` 态下生效）。
    pub sys_btn_hovered_id: Option<usize>,
    /// Backlog 履历状态。
    pub backlog: BacklogState,
    /// 默认转场速度（`SC 27`）。
    pub default_effect_speed: i32,
    /// 右键菜单是否允许触发（`SC 73`）。
    pub rclick_enabled: bool,
    /// Skip 快进开关（`SC 76`）。
    pub skip_active: bool,
    /// Auto 自动播放开关（`SC 121`）。
    pub auto_active: bool,
    /// 消息框是否处于右键隐藏状态（`SC 60`）。
    pub message_box_hidden: bool,
    /// 存档缩略图尺寸与模式（`SC 94`, `SC 136`）。
    pub save_thumb_size: (i32, i32),
    pub save_thumb_mode: String,
    /// 引擎特殊标记（`SC 89`）。
    pub special_flags: [bool; 8],
    /// 脏标记。
    pub dirty: DirtyFlags,
    /// 待宿主消费的一次性事件队列。
    pub events: Vec<VmEvent>,
}

impl Default for StageState {
    fn default() -> Self {
        Self {
            window_title: String::new(),
            main_stage: StageContext::default(),
            rclick_stage: StageContext::default(),
            in_rclick_menu: false,
            msg_windows: Vec::new(),
            audio_channels: Vec::new(),
            sound_packs: Vec::new(),
            sys_buttons: Vec::new(),
            sys_btn_layer: 0,
            sys_btn_erase_id: 0,
            sys_btn_backlog_id: 2,
            sys_btn_hovered_id: None,
            backlog: BacklogState::default(),
            default_effect_speed: 24,
            rclick_enabled: false,
            skip_active: false,
            auto_active: false,
            message_box_hidden: false,
            save_thumb_size: (120, 90),
            save_thumb_mode: "SAVETHUMBNAIL_AUTOGENERATE".to_string(),
            special_flags: [false; 8],
            dirty: DirtyFlags::default(),
            events: Vec::new(),
        }
    }
}

impl StageState {
    /// 获取当前活动舞台上下文（`in_rclick_menu ? rclick_stage : main_stage`）。
    #[inline]
    pub fn active_stage(&self) -> &StageContext {
        if self.in_rclick_menu {
            &self.rclick_stage
        } else {
            &self.main_stage
        }
    }

    /// 可变获取当前活动舞台上下文。
    #[inline]
    pub fn active_stage_mut(&mut self) -> &mut StageContext {
        if self.in_rclick_menu {
            &mut self.rclick_stage
        } else {
            &mut self.main_stage
        }
    }

    /// 填满模式防裁切红线：判断当前是否处于全屏原生 UI 态而必须自动回退 4:3 原比例居中。
    ///
    /// - 设置菜单 (`in_rclick_menu`)、存档页 (`save_load_map`)、标题/选项/图鉴/回想/音乐/编辑热区 (`clickable_map`)、
    ///   Backlog 履历 (`backlog.visible`) 均自动回退 4:3 居中；
    /// - 普通 ADV 演出推文态返回 `false`（允许填满模式采底对齐偏置）。
    pub fn should_force_4x3_fit(&self) -> bool {
        self.in_rclick_menu
            || self.backlog.visible
            || self.active_stage().clickable_map.is_some()
            || self.active_stage().save_load_map.is_some()
    }

    /// 排空并返回全部未消费的宿主事件。
    pub fn drain_events(&mut self) -> Vec<VmEvent> {
        std::mem::take(&mut self.events)
    }

    /// 根据 `common_int` 计算指定声道当前实时音量（dB）与声像，并同步更新声道状态。
    pub fn refresh_channel_volume(&mut self, ch: usize, common_int: &[i32]) -> Option<f32> {
        let slot = self.audio_channels.get_mut(ch)?;
        let vol_raw = slot
            .vol_com_idx
            .and_then(|idx| common_int.get(idx).copied())
            .unwrap_or(100);
        let db = directsound_vol_to_db(vol_raw);
        slot.current_db = db;
        self.dirty.audio = true;
        self.events.push(VmEvent::UpdateAudioVolume {
            channel: ch,
            volume_db: db,
        });
        Some(db)
    }

    /// 同步声道声像 Pan。
    pub fn refresh_channel_pan(&mut self, ch: usize, common_int: &[i32]) -> Option<f32> {
        let slot = self.audio_channels.get_mut(ch)?;
        let pan_raw = slot
            .pan_com_idx
            .and_then(|idx| common_int.get(idx).copied())
            .unwrap_or(0);
        let pan = pan_to_balance(pan_raw);
        slot.current_pan = pan;
        self.dirty.audio = true;
        self.events.push(VmEvent::UpdateAudioPan { channel: ch, pan });
        Some(pan)
    }

    /// 触发角色语音播放（含 7 角色 0 档禁播判断）。
    pub fn trigger_voice_playback(
        &mut self,
        voice_ch: usize,
        voice_name: &str,
        char_com_idx: Option<usize>,
        common_int: &[i32],
    ) -> bool {
        let master_vol = self
            .audio_channels
            .get(voice_ch)
            .and_then(|c| c.vol_com_idx)
            .and_then(|idx| common_int.get(idx).copied())
            .unwrap_or(100);
        let char_vol = char_com_idx
            .and_then(|idx| common_int.get(idx).copied())
            .unwrap_or(100);

        let Some(gain_db) = effective_voice_gain_db(master_vol, char_vol) else {
            self.events.push(VmEvent::VoiceSuppressedByZeroVolume {
                voice_name: voice_name.to_string(),
                char_com_idx,
            });
            return false;
        };

        let pan = self
            .audio_channels
            .get(voice_ch)
            .and_then(|c| c.pan_com_idx)
            .and_then(|idx| common_int.get(idx).copied())
            .map(pan_to_balance)
            .unwrap_or(0.0);

        if let Some(ch_state) = self.audio_channels.get_mut(voice_ch) {
            ch_state.sound_name = Some(voice_name.to_string());
            ch_state.looping = false;
            ch_state.playing = true;
            ch_state.current_db = gain_db;
            ch_state.current_pan = pan;
        }
        self.dirty.audio = true;
        self.events.push(VmEvent::PlayAudio {
            channel: voice_ch,
            bus: AudioBus::Voice,
            name: voice_name.to_string(),
            looping: false,
            external_stream: false,
            volume_db: gain_db,
            pan,
        });
        true
    }
}
