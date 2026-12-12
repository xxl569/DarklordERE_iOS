extends Control
class_name LcseMainController

## ダークロード ERE (LC-ScriptEngine 1.661) Godot 4.3 表现层
## 严格遵守单向数据流（No Double State）：Rust `LcseEngine` 维护唯一真相源，
## 本脚本仅按脏标记增量刷新 17 主图层 + 2 RClick 固定槽位、5 消息窗、4-Bus 音频与双轨触控。

const LOGICAL_W := 800.0
const LOGICAL_H := 600.0
const MAIN_LAYER_SLOTS := 17
const RCLICK_LAYER_SLOTS := 2
const MSG_WINDOW_SLOTS := 5
const SYS_BUTTON_SLOTS := 10
const SAVELOAD_SLOT_POOL_SIZE := 10
const AUDIO_CHANNEL_COUNT := 11
const LONG_PRESS_MS := 450
const SWIPE_UP_MIN_DY := 60.0
const TAP_MAX_MOVE_PX := 28.0
const WAIT_INDICATOR_BASE_POS := Vector2(720.0, 540.0)

const REQUIRED_PACK_FILES := [
	"lcsebody1.lst",
	"lcsebody1",
	"soundpacksevo.lst",
	"soundpacksevo",
]

var engine: Object = null
var is_mounted: bool = false
var mounted_asset_dir: String = ""
var mounted_save_dir: String = ""
var font_cnjp: Font = null
var transition_shader: Shader = null

# 唯一坐标映射参数
var stage_scale: Vector2 = Vector2.ONE
var stage_origin: Vector2 = Vector2.ZERO
var current_display_mode: int = 0
var current_force_4x3: bool = true
var current_in_rclick: bool = false
var sidebar_collapsed: bool = false
var sidebar_user_collapsed: bool = false
var _was_use_fill: bool = false
var _wait_blink_t: float = 0.0
var _modal_locked: bool = false

# 固定槽位容器
var bg_backdrop: ColorRect
var stage_root: Control
var main_layer_slots: Array[Control] = []
var main_layer_keys: Array[String] = []
var sys_btn_layer_root: Control
var sys_btn_slots: Array[TextureRect] = []
var sys_btn_keys: Array[String] = []
var msg_window_root: Control
var msg_window_labels: Array[Label] = []
var msg_wait_indicator: Label
var rclick_layer_root: Control
var rclick_layer_slots: Array[Control] = []
var rclick_layer_keys: Array[String] = []
var saveload_overlay: Control
var saveload_slot_panels: Array[PanelContainer] = []
var saveload_slot_labels: Array[Label] = []
var saveload_slot_style_normal: StyleBoxFlat
var saveload_slot_style_hover: StyleBoxFlat
var static_chip_root: Control
var static_chip_sig: String = ""
var hover_highlight_root: Control
var hover_highlight_key: String = ""
var transition_rect: TextureRect
var transition_mat: ShaderMaterial
var transition_active: bool = false
var last_stage_snapshot_tex: ImageTexture = null

# iOS 生命周期与内存防崩状态
var app_suspended: bool = false
var memory_warning_count: int = 0
var paused_audio_channels: Array[int] = []

# 模态层（严格阻断穿透）
var backlog_overlay: PanelContainer
var backlog_bg_rect: TextureRect
var backlog_bg_key: String = ""
var backlog_scroll: ScrollContainer
var backlog_list: VBoxContainer
var msgbox_overlay: ColorRect
var msgbox_title_label: Label
var msgbox_body_label: Label
var missing_asset_overlay: ColorRect
var missing_asset_label: Label

# 左右黑边可折叠半透明快捷栏（优先拦截事件防穿透）
var sidebar_layer: Control
var left_sidebar: PanelContainer
var right_sidebar: PanelContainer
var sidebar_toggle_btn: Button
var sidebar_buttons: Array[Button] = []
var btn_auto: Button
var btn_skip: Button
var btn_mode: Button
var btn_unlock: Button

# 4-Bus 11 声道固定播放器池
var audio_root: Node
var audio_players: Array[AudioStreamPlayer] = []
var audio_fades: Dictionary = {} # ch -> {elapsed, duration, start_db}
var bus_panner_effects: Dictionary = {} # bus_name -> AudioEffectPanner
var channel_pans: Array[float] = []

# 触控手势状态
var active_touches: Dictionary = {} # index -> {start_pos, pos, start_ms}
var multi_touch_seen: bool = false
var multi_touch_max_move: float = 0.0
var multi_touch_start_ms: int = 0
var long_press_skip_active: bool = false

# 运行统计（供自动化测试核验）
var stats_events_seen: Dictionary = {}
var stats_audio_played: Array[Dictionary] = []
var stats_sidebar_clicks: int = 0
var stats_stage_taps: int = 0
var auto_step_enabled: bool = true


func _ready() -> void:
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	font_cnjp = _make_fallback_system_font()
	transition_shader = load("res://assets/shaders/transition.gdshader")
	_ensure_audio_buses()
	_build_scene_tree()
	get_viewport().size_changed.connect(_on_viewport_resized)
	compute_stage_layout()

	if not ClassDB.class_exists(&"LcseEngine"):
		_show_missing_assets("未加载到 Rust GDExtension (LcseEngine)。\n请确认 res://bin/lcse_godot.dll 或 iOS 静态库已正确链接。")
		return

	engine = ClassDB.instantiate(&"LcseEngine")
	_try_auto_mount()


func _notification(what: int) -> void:
	match what:
		NOTIFICATION_APPLICATION_PAUSED, NOTIFICATION_APPLICATION_FOCUS_OUT:
			_on_app_suspend()
		NOTIFICATION_APPLICATION_RESUMED, NOTIFICATION_APPLICATION_FOCUS_IN:
			_on_app_resume()
		NOTIFICATION_OS_MEMORY_WARNING:
			_on_os_memory_warning()
		NOTIFICATION_PREDELETE:
			shutdown_cleanly()


func _on_app_suspend() -> void:
	if app_suspended:
		return
	app_suspended = true
	# 切后台立即持久化当前全局设置、归还 2.52 GiB mmap 物理页，挂起音频并暂停 Auto/Timer 推进
	if engine != null and is_mounted:
		engine.persist_global_json()
		engine.advise_mmap_dontneed()
	paused_audio_channels.clear()
	for ch in range(audio_players.size()):
		if is_instance_valid(audio_players[ch]) and audio_players[ch].playing:
			audio_players[ch].stream_paused = true
			paused_audio_channels.append(ch)
	AudioServer.set_bus_mute(0, true)


func _on_app_resume() -> void:
	if app_suspended:
		app_suspended = false
		AudioServer.set_bus_mute(0, false)
		for ch in paused_audio_channels:
			if ch >= 0 and ch < audio_players.size() and is_instance_valid(audio_players[ch]):
				audio_players[ch].stream_paused = false
		paused_audio_channels.clear()
	# iOS 后台拷包切回前台自动重扫 BYOA
	if not is_mounted and engine != null:
		_try_auto_mount()


func _on_os_memory_warning() -> void:
	memory_warning_count += 1
	# 收到 iOS 低内存警告：立刻裁剪纹理 LRU 至 16 MiB 安全水位，并释放当前不可见图层槽位纹理
	if engine != null and is_mounted:
		engine.trim_texture_cache(16777216)
	for i in range(main_layer_slots.size()):
		if is_instance_valid(main_layer_slots[i]) and not main_layer_slots[i].visible:
			_clear_slot_children(main_layer_slots[i])
			main_layer_keys[i] = ""
	for i in range(rclick_layer_slots.size()):
		if is_instance_valid(rclick_layer_slots[i]) and not rclick_layer_slots[i].visible:
			_clear_slot_children(rclick_layer_slots[i])
			rclick_layer_keys[i] = ""
	if not transition_active and is_instance_valid(transition_rect):
		transition_rect.texture = null
		last_stage_snapshot_tex = null


func _exit_tree() -> void:
	shutdown_cleanly()


func shutdown_cleanly() -> void:
	# 释放所有纹理与音频流资源，确保 0 RID 泄漏
	for i in range(main_layer_slots.size()):
		if is_instance_valid(main_layer_slots[i]):
			_clear_slot_children(main_layer_slots[i])
	for i in range(rclick_layer_slots.size()):
		if is_instance_valid(rclick_layer_slots[i]):
			_clear_slot_children(rclick_layer_slots[i])
	for i in range(sys_btn_slots.size()):
		if is_instance_valid(sys_btn_slots[i]):
			sys_btn_slots[i].texture = null
	if is_instance_valid(static_chip_root):
		_clear_slot_children(static_chip_root)
		static_chip_sig = ""
	if is_instance_valid(hover_highlight_root):
		_clear_slot_children(hover_highlight_root)
		hover_highlight_key = ""
	if is_instance_valid(saveload_overlay):
		saveload_overlay.visible = false
	for i in range(saveload_slot_panels.size()):
		if is_instance_valid(saveload_slot_panels[i]):
			saveload_slot_panels[i].visible = false
	for i in range(saveload_slot_labels.size()):
		if is_instance_valid(saveload_slot_labels[i]):
			saveload_slot_labels[i].text = ""
	if is_instance_valid(backlog_bg_rect):
		backlog_bg_rect.texture = null
		backlog_bg_key = ""
	if is_instance_valid(backlog_list):
		for c in backlog_list.get_children():
			c.queue_free()
	if is_instance_valid(transition_rect):
		transition_rect.texture = null
	if transition_mat != null:
		transition_mat.set_shader_parameter("rule_tex", null)
	last_stage_snapshot_tex = null
	for p in audio_players:
		if is_instance_valid(p):
			p.stop()
			p.stream = null
	audio_fades.clear()
	for bname in bus_panner_effects.keys():
		var bidx := AudioServer.get_bus_index(str(bname))
		var eff: AudioEffect = bus_panner_effects[bname]
		if bidx != -1 and eff != null:
			for ei in range(AudioServer.get_bus_effect_count(bidx) - 1, -1, -1):
				if AudioServer.get_bus_effect(bidx, ei) == eff:
					AudioServer.remove_bus_effect(bidx, ei)
					break
	bus_panner_effects.clear()
	# 等待音频混音线程排空 AudioStreamPlaybackOggVorbis 引用，确保退出时 0 ObjectDB/RID 泄漏
	AudioServer.lock()
	AudioServer.unlock()
	OS.delay_msec(60)
	if engine != null:
		engine.unmount_game()
		engine = null
	is_mounted = false


func _ensure_audio_buses() -> void:
	var required_buses := ["BGM", "Env", "SE", "Voice"]
	bus_panner_effects.clear()
	for bname in required_buses:
		var idx := AudioServer.get_bus_index(bname)
		if idx == -1:
			idx = AudioServer.bus_count
			AudioServer.add_bus(idx)
			AudioServer.set_bus_name(idx, bname)
			AudioServer.set_bus_send(idx, &"Master")
		var panner: AudioEffectPanner = null
		for ei in range(AudioServer.get_bus_effect_count(idx)):
			var e := AudioServer.get_bus_effect(idx, ei)
			if e is AudioEffectPanner:
				panner = e as AudioEffectPanner
				break
		if panner == null:
			panner = AudioEffectPanner.new()
			panner.pan = 0.0
			AudioServer.add_bus_effect(idx, panner)
		bus_panner_effects[bname] = panner
	channel_pans.clear()
	for _c in range(AUDIO_CHANNEL_COUNT):
		channel_pans.append(0.0)


func _channel_bus_name(ch: int) -> StringName:
	if ch == 0:
		return &"BGM"
	if ch == 1 or ch == 2 or ch == 4:
		return &"SE"
	if ch == 3:
		return &"Voice"
	return &"Env"


func _build_scene_tree() -> void:
	# 1. 全屏黑底
	bg_backdrop = ColorRect.new()
	bg_backdrop.name = "BgBackdrop"
	bg_backdrop.color = Color.BLACK
	bg_backdrop.set_anchors_preset(Control.PRESET_FULL_RECT)
	bg_backdrop.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(bg_backdrop)

	# 2. 800x600 逻辑舞台根容器
	stage_root = Control.new()
	stage_root.name = "StageRoot"
	stage_root.size = Vector2(LOGICAL_W, LOGICAL_H)
	stage_root.clip_contents = true
	stage_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(stage_root)

	# 2.1 主舞台 17 固定图层槽位（严格按原版 lcsebody.exe 0x442090 倒序入树：Layer 16 最底 -> Layer 0 最顶）
	var main_layers_node := Control.new()
	main_layers_node.name = "MainLayers"
	main_layers_node.size = Vector2(LOGICAL_W, LOGICAL_H)
	main_layers_node.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(main_layers_node)
	main_layer_slots.resize(MAIN_LAYER_SLOTS)
	main_layer_keys.resize(MAIN_LAYER_SLOTS)
	for i in range(MAIN_LAYER_SLOTS - 1, -1, -1):
		var slot := Control.new()
		slot.name = "MainLayer_%02d" % i
		slot.visible = false
		slot.mouse_filter = Control.MOUSE_FILTER_IGNORE
		main_layers_node.add_child(slot)
		main_layer_slots[i] = slot
		main_layer_keys[i] = ""

	# 2.2 常驻 HUD 系统按钮层 (10 固定槽)
	sys_btn_layer_root = Control.new()
	sys_btn_layer_root.name = "SysButtonsLayer"
	sys_btn_layer_root.size = Vector2(LOGICAL_W, LOGICAL_H)
	sys_btn_layer_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(sys_btn_layer_root)
	for i in range(SYS_BUTTON_SLOTS):
		var tr := TextureRect.new()
		tr.name = "SysBtn_%d" % i
		tr.visible = false
		tr.mouse_filter = Control.MOUSE_FILTER_IGNORE
		tr.stretch_mode = TextureRect.STRETCH_KEEP
		sys_btn_layer_root.add_child(tr)
		sys_btn_slots.append(tr)
		sys_btn_keys.append("")

	# 2.3 消息窗口层 (5 固定槽)
	msg_window_root = Control.new()
	msg_window_root.name = "MsgWindowsLayer"
	msg_window_root.size = Vector2(LOGICAL_W, LOGICAL_H)
	msg_window_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(msg_window_root)
	for i in range(MSG_WINDOW_SLOTS):
		var lbl := Label.new()
		lbl.name = "MsgWin_%d" % i
		lbl.autowrap_mode = TextServer.AUTOWRAP_ARBITRARY
		lbl.clip_text = true
		lbl.mouse_filter = Control.MOUSE_FILTER_IGNORE
		if font_cnjp != null:
			lbl.add_theme_font_override(&"font", font_cnjp)
		lbl.add_theme_font_size_override(&"font_size", 24)
		lbl.add_theme_color_override(&"font_color", Color.WHITE)
		lbl.add_theme_color_override(&"font_shadow_color", Color(0, 0, 0, 0.85))
		lbl.add_theme_constant_override(&"shadow_offset_x", 1)
		lbl.add_theme_constant_override(&"shadow_offset_y", 1)
		msg_window_root.add_child(lbl)
		msg_window_labels.append(lbl)

	msg_wait_indicator = Label.new()
	msg_wait_indicator.name = "WaitClickIndicator"
	msg_wait_indicator.text = "▼"
	msg_wait_indicator.visible = false
	msg_wait_indicator.position = WAIT_INDICATOR_BASE_POS
	msg_wait_indicator.mouse_filter = Control.MOUSE_FILTER_IGNORE
	if font_cnjp != null:
		msg_wait_indicator.add_theme_font_override(&"font", font_cnjp)
	msg_wait_indicator.add_theme_font_size_override(&"font_size", 18)
	msg_wait_indicator.add_theme_color_override(&"font_color", Color(1.0, 0.88, 0.45, 0.95))
	msg_wait_indicator.add_theme_color_override(&"font_shadow_color", Color(0, 0, 0, 0.85))
	msg_wait_indicator.add_theme_constant_override(&"shadow_offset_x", 1)
	msg_wait_indicator.add_theme_constant_override(&"shadow_offset_y", 1)
	msg_window_root.add_child(msg_wait_indicator)

	# 2.4 RClick 独立子舞台 (2 固定槽，倒序入树：Layer 1 底图最底 -> Layer 0 最顶)
	rclick_layer_root = Control.new()
	rclick_layer_root.name = "RClickLayers"
	rclick_layer_root.size = Vector2(LOGICAL_W, LOGICAL_H)
	rclick_layer_root.visible = false
	rclick_layer_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(rclick_layer_root)
	rclick_layer_slots.resize(RCLICK_LAYER_SLOTS)
	rclick_layer_keys.resize(RCLICK_LAYER_SLOTS)
	for i in range(RCLICK_LAYER_SLOTS - 1, -1, -1):
		var rslot := Control.new()
		rslot.name = "RClickLayer_%d" % i
		rslot.visible = false
		rslot.mouse_filter = Control.MOUSE_FILTER_IGNORE
		rclick_layer_root.add_child(rslot)
		rclick_layer_slots[i] = rslot
		rclick_layer_keys[i] = ""

	# 2.5 ClickableMap / SaveLoadMap 静态按钮底图切块层（常态 state=1 + 禁用/选中亮灯态 state=0）
	static_chip_root = Control.new()
	static_chip_root.name = "StaticChipOverlay"
	static_chip_root.size = Vector2(LOGICAL_W, LOGICAL_H)
	static_chip_root.visible = false
	static_chip_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(static_chip_root)

	# 2.55 热区悬停高亮层（悬停态 state=2，位于底图之上、槽位文字之下）
	hover_highlight_root = Control.new()
	hover_highlight_root.name = "HoverHighlight"
	hover_highlight_root.size = Vector2(LOGICAL_W, LOGICAL_H)
	hover_highlight_root.visible = false
	hover_highlight_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(hover_highlight_root)

	# 2.6 Save/Load 槽位底框与文字固定 10 槽复用池（对齐原版 DrawSlot，禁止切 _sl_chip 与高频重建）
	saveload_overlay = Control.new()
	saveload_overlay.name = "SaveLoadOverlay"
	saveload_overlay.size = Vector2(LOGICAL_W, LOGICAL_H)
	saveload_overlay.visible = false
	saveload_overlay.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(saveload_overlay)

	saveload_slot_style_normal = StyleBoxFlat.new()
	saveload_slot_style_normal.bg_color = Color(0.06, 0.05, 0.11, 0.76)
	saveload_slot_style_normal.border_color = Color(0.55, 0.48, 0.36, 0.58)
	saveload_slot_style_normal.set_border_width_all(1)
	saveload_slot_style_normal.set_corner_radius_all(4)
	saveload_slot_style_normal.content_margin_left = 10
	saveload_slot_style_normal.content_margin_right = 10
	saveload_slot_style_normal.content_margin_top = 6
	saveload_slot_style_normal.content_margin_bottom = 6

	saveload_slot_style_hover = StyleBoxFlat.new()
	saveload_slot_style_hover.bg_color = Color(0.18, 0.14, 0.28, 0.88)
	saveload_slot_style_hover.border_color = Color(0.98, 0.84, 0.45, 0.96)
	saveload_slot_style_hover.set_border_width_all(2)
	saveload_slot_style_hover.set_corner_radius_all(4)
	saveload_slot_style_hover.content_margin_left = 10
	saveload_slot_style_hover.content_margin_right = 10
	saveload_slot_style_hover.content_margin_top = 6
	saveload_slot_style_hover.content_margin_bottom = 6

	saveload_slot_panels.clear()
	saveload_slot_labels.clear()
	for i in range(SAVELOAD_SLOT_POOL_SIZE):
		var panel := PanelContainer.new()
		panel.name = "SaveSlotPanel_%02d" % i
		panel.visible = false
		panel.mouse_filter = Control.MOUSE_FILTER_IGNORE
		panel.add_theme_stylebox_override(&"panel", saveload_slot_style_normal)
		var lbl := Label.new()
		lbl.name = "SaveSlotLabel_%02d" % i
		lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		lbl.size_flags_vertical = Control.SIZE_EXPAND_FILL
		lbl.autowrap_mode = TextServer.AUTOWRAP_ARBITRARY
		lbl.clip_text = true
		lbl.mouse_filter = Control.MOUSE_FILTER_IGNORE
		if font_cnjp != null:
			lbl.add_theme_font_override(&"font", font_cnjp)
		lbl.add_theme_font_size_override(&"font_size", 14)
		lbl.add_theme_color_override(&"font_color", Color.WHITE)
		lbl.add_theme_color_override(&"font_shadow_color", Color(0, 0, 0, 0.92))
		lbl.add_theme_constant_override(&"shadow_offset_x", 1)
		lbl.add_theme_constant_override(&"shadow_offset_y", 1)
		panel.add_child(lbl)
		saveload_overlay.add_child(panel)
		saveload_slot_panels.append(panel)
		saveload_slot_labels.append(lbl)

	# 2.7 转场着色器覆盖层 (Metal / GLES3 兼容)
	transition_rect = TextureRect.new()
	transition_rect.name = "TransitionOverlay"
	transition_rect.size = Vector2(LOGICAL_W, LOGICAL_H)
	transition_rect.visible = false
	transition_rect.mouse_filter = Control.MOUSE_FILTER_IGNORE
	transition_rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	transition_rect.stretch_mode = TextureRect.STRETCH_SCALE
	if transition_shader != null:
		transition_mat = ShaderMaterial.new()
		transition_mat.shader = transition_shader
		transition_rect.material = transition_mat
	stage_root.add_child(transition_rect)

	# 2.8 Backlog 履历模态层
	_build_backlog_overlay()

	# 2.9 MsgBox 模态确认层
	_build_msgbox_overlay()

	# 3. 16:9 左右黑边可折叠半透明快捷栏（优先拦截点击防穿透）
	_build_sidebar_layer()

	# 4. BYOA 缺包指引层
	_build_missing_asset_overlay()

	# 5. 4-Bus 11 声道音频播放器
	audio_root = Node.new()
	audio_root.name = "AudioRoot"
	add_child(audio_root)
	for ch in range(AUDIO_CHANNEL_COUNT):
		var player := AudioStreamPlayer.new()
		player.name = "AudioCh_%02d" % ch
		player.bus = _channel_bus_name(ch)
		var captured_ch := ch
		player.finished.connect(func() -> void: _on_audio_channel_finished(captured_ch))
		audio_root.add_child(player)
		audio_players.append(player)


func _build_backlog_overlay() -> void:
	backlog_overlay = PanelContainer.new()
	backlog_overlay.name = "BacklogOverlay"
	backlog_overlay.size = Vector2(LOGICAL_W, LOGICAL_H)
	backlog_overlay.visible = false
	backlog_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	var style := StyleBoxFlat.new()
	style.bg_color = Color(0.05, 0.04, 0.08, 0.97)
	style.set_content_margin_all(0)
	backlog_overlay.add_theme_stylebox_override(&"panel", style)
	stage_root.add_child(backlog_overlay)

	backlog_bg_rect = TextureRect.new()
	backlog_bg_rect.name = "BacklogBgTex"
	backlog_bg_rect.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	backlog_bg_rect.size_flags_vertical = Control.SIZE_EXPAND_FILL
	backlog_bg_rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	backlog_bg_rect.stretch_mode = TextureRect.STRETCH_SCALE
	backlog_bg_rect.modulate = Color(1.0, 1.0, 1.0, 0.28)
	backlog_bg_rect.mouse_filter = Control.MOUSE_FILTER_IGNORE
	backlog_overlay.add_child(backlog_bg_rect)

	var margin := MarginContainer.new()
	margin.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	margin.size_flags_vertical = Control.SIZE_EXPAND_FILL
	margin.add_theme_constant_override(&"margin_left", 24)
	margin.add_theme_constant_override(&"margin_right", 24)
	margin.add_theme_constant_override(&"margin_top", 18)
	margin.add_theme_constant_override(&"margin_bottom", 18)
	backlog_overlay.add_child(margin)

	var vbox := VBoxContainer.new()
	vbox.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	vbox.size_flags_vertical = Control.SIZE_EXPAND_FILL
	margin.add_child(vbox)

	var header := HBoxContainer.new()
	vbox.add_child(header)
	var title := Label.new()
	title.text = "对白履历 (Backlog)"
	title.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	if font_cnjp != null:
		title.add_theme_font_override(&"font", font_cnjp)
	title.add_theme_font_size_override(&"font_size", 22)
	header.add_child(title)

	var close_btn := Button.new()
	close_btn.text = "关闭返回"
	close_btn.custom_minimum_size = Vector2(104, 36)
	close_btn.pressed.connect(func() -> void:
		if engine != null:
			engine.close_backlog()
	)
	header.add_child(close_btn)

	backlog_scroll = ScrollContainer.new()
	backlog_scroll.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	backlog_scroll.size_flags_vertical = Control.SIZE_EXPAND_FILL
	vbox.add_child(backlog_scroll)

	backlog_list = VBoxContainer.new()
	backlog_list.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	backlog_scroll.add_child(backlog_list)


func _build_msgbox_overlay() -> void:
	msgbox_overlay = ColorRect.new()
	msgbox_overlay.name = "MsgBoxOverlay"
	msgbox_overlay.size = Vector2(LOGICAL_W, LOGICAL_H)
	msgbox_overlay.color = Color(0, 0, 0, 0.65)
	msgbox_overlay.visible = false
	msgbox_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	stage_root.add_child(msgbox_overlay)

	var panel := PanelContainer.new()
	panel.position = Vector2(180, 190)
	panel.size = Vector2(440, 220)
	var pstyle := StyleBoxFlat.new()
	pstyle.bg_color = Color(0.11, 0.09, 0.14, 0.96)
	pstyle.border_color = Color(0.75, 0.62, 0.35, 0.9)
	pstyle.set_border_width_all(2)
	pstyle.set_corner_radius_all(8)
	pstyle.set_content_margin_all(20)
	panel.add_theme_stylebox_override(&"panel", pstyle)
	msgbox_overlay.add_child(panel)

	var vbox := VBoxContainer.new()
	vbox.add_theme_constant_override(&"separation", 16)
	panel.add_child(vbox)

	msgbox_title_label = Label.new()
	msgbox_title_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	if font_cnjp != null:
		msgbox_title_label.add_theme_font_override(&"font", font_cnjp)
	msgbox_title_label.add_theme_font_size_override(&"font_size", 22)
	vbox.add_child(msgbox_title_label)

	msgbox_body_label = Label.new()
	msgbox_body_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	msgbox_body_label.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	msgbox_body_label.size_flags_vertical = Control.SIZE_EXPAND_FILL
	if font_cnjp != null:
		msgbox_body_label.add_theme_font_override(&"font", font_cnjp)
	msgbox_body_label.add_theme_font_size_override(&"font_size", 18)
	vbox.add_child(msgbox_body_label)

	var hbox := HBoxContainer.new()
	hbox.alignment = BoxContainer.ALIGNMENT_CENTER
	hbox.add_theme_constant_override(&"separation", 32)
	vbox.add_child(hbox)

	var btn_yes := Button.new()
	btn_yes.name = "MsgBoxYes"
	btn_yes.text = "是 (确认)"
	btn_yes.custom_minimum_size = Vector2(120, 40)
	btn_yes.pressed.connect(func() -> void:
		if engine != null:
			engine.submit_msgbox_result(true)
	)
	hbox.add_child(btn_yes)

	var btn_no := Button.new()
	btn_no.name = "MsgBoxNo"
	btn_no.text = "否 (取消)"
	btn_no.custom_minimum_size = Vector2(120, 40)
	btn_no.pressed.connect(func() -> void:
		if engine != null:
			engine.submit_msgbox_result(false)
	)
	hbox.add_child(btn_no)


func _make_sidebar_panel_style() -> StyleBoxFlat:
	var st := StyleBoxFlat.new()
	st.bg_color = Color(0.06, 0.05, 0.09, 0.62)
	st.border_color = Color(0.70, 0.58, 0.36, 0.45)
	st.set_border_width_all(1)
	st.set_corner_radius_all(8)
	st.set_content_margin_all(8)
	return st


func _make_sidebar_button(label_text: String, cb: Callable) -> Button:
	var b := Button.new()
	b.text = label_text
	b.custom_minimum_size = Vector2(96, 44)
	b.focus_mode = Control.FOCUS_NONE
	b.mouse_filter = Control.MOUSE_FILTER_STOP
	if font_cnjp != null:
		b.add_theme_font_override(&"font", font_cnjp)
	b.add_theme_font_size_override(&"font_size", 15)
	b.pressed.connect(func() -> void:
		if _modal_locked:
			return
		stats_sidebar_clicks += 1
		cb.call()
	)
	sidebar_buttons.append(b)
	return b


func _build_sidebar_layer() -> void:
	sidebar_layer = Control.new()
	sidebar_layer.name = "SidebarLayer"
	sidebar_layer.set_anchors_preset(Control.PRESET_FULL_RECT)
	sidebar_layer.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(sidebar_layer)

	# 顶部折叠开关按钮
	sidebar_toggle_btn = _make_sidebar_button("« 隐藏栏", _on_toggle_sidebar)
	sidebar_toggle_btn.name = "SidebarToggleBtn"
	sidebar_toggle_btn.custom_minimum_size = Vector2(92, 34)
	sidebar_toggle_btn.position = Vector2(10, 10)
	sidebar_layer.add_child(sidebar_toggle_btn)

	# 左侧黑边半透明快捷栏
	left_sidebar = PanelContainer.new()
	left_sidebar.name = "LeftSidebar"
	left_sidebar.mouse_filter = Control.MOUSE_FILTER_STOP
	left_sidebar.add_theme_stylebox_override(&"panel", _make_sidebar_panel_style())
	sidebar_layer.add_child(left_sidebar)

	var lv := VBoxContainer.new()
	lv.add_theme_constant_override(&"separation", 8)
	left_sidebar.add_child(lv)
	lv.add_child(_make_sidebar_button("菜单", func() -> void:
		if engine != null:
			engine.submit_rclick()
	))
	lv.add_child(_make_sidebar_button("履历", func() -> void:
		if engine != null:
			engine.open_backlog_shortcut()
	))
	btn_auto = _make_sidebar_button("自动:关", func() -> void:
		if engine != null:
			var sum: Dictionary = engine.get_stage_summary()
			engine.set_auto_active(not bool(sum.get("auto_active", false)))
	)
	lv.add_child(btn_auto)
	btn_skip = _make_sidebar_button("快进:关", func() -> void:
		if engine != null:
			var sum: Dictionary = engine.get_stage_summary()
			engine.set_skip_active(not bool(sum.get("skip_active", false)))
	)
	lv.add_child(btn_skip)
	lv.add_child(_make_sidebar_button("隐框", func() -> void:
		if engine != null:
			engine.toggle_hide_message_box()
	))

	# 右侧黑边半透明快捷栏
	right_sidebar = PanelContainer.new()
	right_sidebar.name = "RightSidebar"
	right_sidebar.mouse_filter = Control.MOUSE_FILTER_STOP
	right_sidebar.add_theme_stylebox_override(&"panel", _make_sidebar_panel_style())
	sidebar_layer.add_child(right_sidebar)

	var rv := VBoxContainer.new()
	rv.add_theme_constant_override(&"separation", 8)
	right_sidebar.add_child(rv)
	btn_mode = _make_sidebar_button("画面:4:3", func() -> void:
		if engine != null:
			var next_mode := 1 if current_display_mode == 0 else 0
			engine.set_display_mode(next_mode)
	)
	rv.add_child(btn_mode)
	btn_unlock = _make_sidebar_button("全解锁:关", func() -> void:
		if engine != null:
			var sum: Dictionary = engine.get_stage_summary()
			engine.set_unlock_all_view(not bool(sum.get("unlock_all_view", false)))
			_sync_all_views(true)
	)
	rv.add_child(btn_unlock)
	rv.add_child(_make_sidebar_button("快存", func() -> void:
		if engine != null:
			_inject_now_timestamp()
			engine.save_slot_now(0)
	))
	rv.add_child(_make_sidebar_button("快读", func() -> void:
		if engine != null:
			engine.load_slot_now(0)
	))
	rv.add_child(_make_sidebar_button("回标题", func() -> void:
		if engine != null:
			engine.return_to_title()
	))


func _build_missing_asset_overlay() -> void:
	missing_asset_overlay = ColorRect.new()
	missing_asset_overlay.name = "MissingAssetOverlay"
	missing_asset_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	missing_asset_overlay.color = Color(0.07, 0.06, 0.10, 0.96)
	missing_asset_overlay.visible = false
	missing_asset_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(missing_asset_overlay)

	var center := CenterContainer.new()
	center.set_anchors_preset(Control.PRESET_FULL_RECT)
	missing_asset_overlay.add_child(center)

	var vbox := VBoxContainer.new()
	vbox.custom_minimum_size = Vector2(640, 320)
	vbox.add_theme_constant_override(&"separation", 18)
	center.add_child(vbox)

	missing_asset_label = Label.new()
	missing_asset_label.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	missing_asset_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	if font_cnjp != null:
		missing_asset_label.add_theme_font_override(&"font", font_cnjp)
	missing_asset_label.add_theme_font_size_override(&"font_size", 20)
	vbox.add_child(missing_asset_label)

	var retry_btn := Button.new()
	retry_btn.text = "重新扫描资产目录"
	retry_btn.custom_minimum_size = Vector2(220, 46)
	retry_btn.size_flags_horizontal = Control.SIZE_SHRINK_CENTER
	retry_btn.pressed.connect(_try_auto_mount)
	vbox.add_child(retry_btn)


func _on_toggle_sidebar() -> void:
	set_sidebar_collapsed(not sidebar_collapsed)


func set_sidebar_collapsed(collapsed: bool) -> void:
	sidebar_collapsed = collapsed
	sidebar_user_collapsed = collapsed
	left_sidebar.visible = not collapsed
	right_sidebar.visible = not collapsed
	sidebar_toggle_btn.text = "» 快捷栏" if collapsed else "« 隐藏栏"
	if engine != null and is_mounted:
		engine.set_sidebar_collapsed(collapsed)


func _layout_sidebars() -> void:
	var vp := get_viewport_rect().size
	var vw := maxf(vp.x, 1.0)
	var vh := maxf(vp.y, 1.0)
	var dpi_scale := maxf(1.0, DisplayServer.screen_get_scale())
	var ui_scale := maxf(1.0, vh / 720.0)
	var min_target_h := 44.0 * (dpi_scale if OS.has_feature("ios") else ui_scale)
	var btn_h := clampf(maxf(44.0 * ui_scale, min_target_h), 44.0, maxf(44.0, (vh - 110.0) / 5.8))
	var btn_w := clampf(96.0 * ui_scale, 96.0, maxf(96.0, vw * 0.14))
	var font_px := clampi(int(round(15.0 * ui_scale)), 15, 28)

	for b in sidebar_buttons:
		if not is_instance_valid(b):
			continue
		if b == sidebar_toggle_btn:
			b.custom_minimum_size = Vector2(maxf(92.0 * ui_scale, btn_w * 0.92), clampf(maxf(36.0 * ui_scale, min_target_h), 36.0, 68.0))
		else:
			b.custom_minimum_size = Vector2(btn_w, btn_h)
		b.add_theme_font_size_override(&"font_size", font_px)

	var pad := roundf(10.0 * ui_scale)
	sidebar_toggle_btn.position = Vector2(pad, pad)
	sidebar_toggle_btn.reset_size()

	var left_w := btn_w + 18.0
	var right_w := btn_w + 18.0
	var bar_h := btn_h * 5.0 + 8.0 * 4.0 + 18.0
	var cy := maxf((vh - bar_h) * 0.5, sidebar_toggle_btn.position.y + sidebar_toggle_btn.size.y + 8.0)

	# 4:3 黑边宽裕时居中落入左右黑边，16:9 拉伸全屏模式时贴紧左右边缘半透明悬浮
	var left_x := maxf((stage_origin.x - left_w) * 0.5, 8.0)
	var right_edge := stage_origin.x + LOGICAL_W * stage_scale.x
	var right_band := vw - right_edge
	var right_x := (right_edge + maxf((right_band - right_w) * 0.5, 4.0)) if right_band >= right_w + 8.0 else (vw - right_w - 8.0)

	left_sidebar.position = Vector2(left_x, cy)
	left_sidebar.size = Vector2(left_w, bar_h)
	right_sidebar.position = Vector2(right_x, cy)
	right_sidebar.size = Vector2(right_w, bar_h)


## 单一坐标映射与无裁切布局（唯一真源）
## - 4:3 居中模式 (`display_mode == 0`)：等比完整居中，左右留黑边安放快捷栏
## - 16:9 拉伸全屏模式 (`display_mode == 1`)：非等比双轴铺满视口（零黑边、100% 无裁切，全屏 UI 与 ADV 统一铺满）
func compute_stage_layout() -> void:
	var vp := get_viewport_rect().size
	var vw := maxf(vp.x, 1.0)
	var vh := maxf(vp.y, 1.0)
	var use_stretch := (current_display_mode == 1)
	if use_stretch:
		stage_scale = Vector2(vw / LOGICAL_W, vh / LOGICAL_H)
		stage_origin = Vector2.ZERO
	else:
		var s := minf(vw / LOGICAL_W, vh / LOGICAL_H)
		stage_scale = Vector2(s, s)
		stage_origin = Vector2(
			(vw - LOGICAL_W * s) * 0.5,
			(vh - LOGICAL_H * s) * 0.5
		)
	if is_instance_valid(stage_root):
		stage_root.position = stage_origin
		stage_root.scale = stage_scale
	if is_instance_valid(left_sidebar):
		# 进入 16:9 拉伸全屏时自动折叠侧边栏防挡游戏画面；退回 4:3 时恢复用户偏好
		if use_stretch and not _was_use_fill:
			sidebar_collapsed = true
			left_sidebar.visible = false
			right_sidebar.visible = false
			sidebar_toggle_btn.text = "» 快捷栏"
		elif not use_stretch and _was_use_fill:
			sidebar_collapsed = sidebar_user_collapsed
			left_sidebar.visible = not sidebar_collapsed
			right_sidebar.visible = not sidebar_collapsed
			sidebar_toggle_btn.text = "» 快捷栏" if sidebar_collapsed else "« 隐藏栏"
		_was_use_fill = use_stretch
		_layout_sidebars()


## 唯一屏幕物理像素 -> 800x600 原生逻辑坐标逆映射函数（双轴 Vector2）
func screen_to_logical(screen_pos: Vector2) -> Vector2i:
	if stage_scale.x <= 0.0001 or stage_scale.y <= 0.0001:
		return Vector2i(-1, -1)
	var lx := int(floor((screen_pos.x - stage_origin.x) / stage_scale.x))
	var ly := int(floor((screen_pos.y - stage_origin.y) / stage_scale.y))
	if lx < 0 or lx >= int(LOGICAL_W) or ly < 0 or ly >= int(LOGICAL_H):
		return Vector2i(-1, -1)
	return Vector2i(lx, ly)


## 800x600 原生逻辑坐标 -> 屏幕物理像素正映射（供测试与坐标核验）
func logical_to_screen(logical_pos: Vector2) -> Vector2:
	return stage_origin + Vector2(logical_pos.x * stage_scale.x, logical_pos.y * stage_scale.y)


func _is_point_in_visible_sidebar(pos: Vector2) -> bool:
	if _modal_locked or not is_instance_valid(sidebar_layer) or not sidebar_layer.visible:
		return false
	if is_instance_valid(sidebar_toggle_btn) and sidebar_toggle_btn.visible:
		if sidebar_toggle_btn.get_global_rect().has_point(pos):
			return true
	if is_instance_valid(left_sidebar) and left_sidebar.visible:
		if left_sidebar.get_global_rect().has_point(pos):
			return true
	if is_instance_valid(right_sidebar) and right_sidebar.visible:
		if right_sidebar.get_global_rect().has_point(pos):
			return true
	return false


func _on_viewport_resized() -> void:
	compute_stage_layout()


# ==================== BYOA 探测与挂载 ====================

func _dir_has_required_packs(dir_path: String) -> bool:
	if dir_path.is_empty() or not DirAccess.dir_exists_absolute(dir_path):
		return false
	var da := DirAccess.open(dir_path)
	if da == null:
		return false
	var found := {}
	da.list_dir_begin()
	var fname := da.get_next()
	while fname != "":
		if not da.current_is_dir():
			found[fname.to_lower()] = true
		fname = da.get_next()
	da.list_dir_end()
	for req in REQUIRED_PACK_FILES:
		if not found.has(req):
			return false
	return true


func _get_cmdline_option(prefix: String) -> String:
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with(prefix):
			return arg.substr(prefix.length())
	for arg in OS.get_cmdline_args():
		if arg.begins_with(prefix):
			return arg.substr(prefix.length())
	return ""


func detect_byoa_asset_dir() -> String:
	var candidates: Array[String] = []
	var cli_dir := _get_cmdline_option("--asset-dir=")
	if not cli_dir.is_empty():
		candidates.append(cli_dir)
	var env_dir := OS.get_environment("LCSE_ASSET_DIR")
	if not env_dir.is_empty():
		candidates.append(env_dir)

	# iOS 上 OS.get_user_data_dir() 即 <App沙盒>/Documents，严禁再拼 /Documents
	var user_dir := OS.get_user_data_dir()
	candidates.append(user_dir)
	candidates.append(user_dir.path_join("DarklordERE_BYOA"))
	candidates.append(user_dir.path_join("ダークロード ERE"))

	# 本地桌面端优先指向精简后的 iOS BYOA 资产目录 raw_games/1，缺失时回退只读原盘目录
	if not OS.has_feature("ios"):
		var proj_root := ProjectSettings.globalize_path("res://")
		candidates.append(proj_root.path_join("../../../raw_games/1").simplify_path())
		candidates.append("U:/anti/yz/raw_games/1")
		candidates.append(proj_root.path_join("../../../raw_games/ダークロード ERE").simplify_path())
		candidates.append("U:/anti/yz/raw_games/ダークロード ERE")

	for c in candidates:
		if _dir_has_required_packs(c):
			return c
	return ""


func detect_save_dir() -> String:
	var cli_save := _get_cmdline_option("--save-dir=")
	if not cli_save.is_empty():
		return cli_save
	var env_save := OS.get_environment("LCSE_SAVE_DIR")
	if not env_save.is_empty():
		return env_save
	return OS.get_user_data_dir().path_join("lcse_saves")


func _try_auto_mount() -> void:
	var asset_dir := detect_byoa_asset_dir()
	if asset_dir.is_empty():
		_show_missing_assets(
			"未检测到原版游戏资产封包。\n\n"
			+ "请通过 iPhone「文件」App 将原盘必要文件（lcsebody1.lst / lcsebody1 / soundPackSEVo.lst / soundPackSEVo / bgm01..12.ogg / uif_config.json / WenQuanYi_CNJP.ttf）原样拷贝至本应用 Documents 目录，切回应用后将自动识别。"
		)
		return
	var save_dir := detect_save_dir()
	mount_paths(asset_dir, save_dir)


func mount_paths(asset_dir: String, save_dir: String) -> bool:
	if engine == null:
		return false
	DirAccess.make_dir_recursive_absolute(save_dir)
	var ok: bool = engine.mount_game(asset_dir, save_dir)
	if not ok:
		_show_missing_assets("资产挂载失败：%s" % str(engine.get_last_error()))
		return false
	is_mounted = true
	mounted_asset_dir = asset_dir
	mounted_save_dir = save_dir
	missing_asset_overlay.visible = false
	_load_external_byoa_font(asset_dir)
	_inject_now_timestamp()
	# 立即推一步初始化并全量同步舞台
	step_and_sync(5000, 0)
	_sync_all_views(true)
	return true


func _make_fallback_system_font() -> Font:
	var sf := SystemFont.new()
	sf.font_names = PackedStringArray([
		"PingFang SC",
		"Hiragino Sans GB",
		"Heiti SC",
		"Microsoft YaHei",
		"Noto Sans CJK SC",
		"Sans-Serif",
	])
	return sf


func _load_external_byoa_font(asset_dir: String) -> void:
	# 外置 TTF 零入壳：从 BYOA 目录按大小写无关查找 WenQuanYi_CNJP.ttf 动态载入 FontFile
	var da := DirAccess.open(asset_dir)
	if da == null:
		return
	var found_path := ""
	da.list_dir_begin()
	while true:
		var fname := da.get_next()
		if fname.is_empty():
			break
		if da.current_is_dir():
			continue
		var lower := fname.to_lower()
		if lower == "wenquanyi_cnjp.ttf":
			found_path = asset_dir.path_join(fname)
			break
		if found_path.is_empty() and (lower.ends_with(".ttf") or lower.ends_with(".otf")):
			found_path = asset_dir.path_join(fname)
	da.list_dir_end()
	if found_path.is_empty():
		return
	var ff := FontFile.new()
	var err := ff.load_dynamic_font(found_path)
	if err != OK:
		return
	font_cnjp = ff
	_apply_font_to_ui()


func _apply_font_to_ui() -> void:
	if font_cnjp == null:
		return
	for lbl in msg_window_labels:
		if is_instance_valid(lbl):
			lbl.add_theme_font_override(&"font", font_cnjp)
	if is_instance_valid(msg_wait_indicator):
		msg_wait_indicator.add_theme_font_override(&"font", font_cnjp)
	for sl in saveload_slot_labels:
		if is_instance_valid(sl):
			sl.add_theme_font_override(&"font", font_cnjp)
	if is_instance_valid(msgbox_title_label):
		msgbox_title_label.add_theme_font_override(&"font", font_cnjp)
	if is_instance_valid(msgbox_body_label):
		msgbox_body_label.add_theme_font_override(&"font", font_cnjp)
	if is_instance_valid(missing_asset_label):
		missing_asset_label.add_theme_font_override(&"font", font_cnjp)
	for btn in sidebar_buttons:
		if is_instance_valid(btn):
			btn.add_theme_font_override(&"font", font_cnjp)
	if is_instance_valid(sidebar_toggle_btn):
		sidebar_toggle_btn.add_theme_font_override(&"font", font_cnjp)


func _show_missing_assets(msg: String) -> void:
	is_mounted = false
	missing_asset_label.text = msg
	missing_asset_overlay.visible = true


func _inject_now_timestamp() -> void:
	if engine == null:
		return
	var dt := Time.get_datetime_dict_from_system()
	var label := "%02d/%02d %02d:%02d" % [
		int(dt.get("month", 1)),
		int(dt.get("day", 1)),
		int(dt.get("hour", 0)),
		int(dt.get("minute", 0)),
	]
	engine.set_timestamp_label(label)


# ==================== 主循环与单向数据流同步 ====================

func _process(delta: float) -> void:
	if app_suspended:
		return
	_tick_audio_fades(delta)
	_tick_wait_indicator_anim(delta)
	_check_long_press_skip()
	if not is_mounted or not auto_step_enabled:
		return
	var dt_ms := clampi(int(round(delta * 1000.0)), 1, 100)
	step_and_sync(4000, dt_ms)


func _tick_wait_indicator_anim(delta: float) -> void:
	if not is_instance_valid(msg_wait_indicator) or not msg_wait_indicator.visible:
		_wait_blink_t = 0.0
		return
	_wait_blink_t += delta
	var pulse := 0.5 + 0.5 * sin(_wait_blink_t * 5.2)
	msg_wait_indicator.modulate.a = 0.45 + 0.55 * pulse
	msg_wait_indicator.position = Vector2(WAIT_INDICATOR_BASE_POS.x, WAIT_INDICATOR_BASE_POS.y + (pulse - 0.5) * 4.0)


func step_and_sync(max_ops: int, dt_ms: int) -> String:
	if engine == null or not is_mounted:
		return "unmounted"
	var yield_kind: String = str(engine.step(max_ops, dt_ms))
	_consume_events()
	_sync_all_views(false)
	return yield_kind


func _consume_events() -> void:
	var events: Array = engine.drain_events()
	for ev_v in events:
		var ev: Dictionary = ev_v
		var etype: String = str(ev.get("type", ""))
		stats_events_seen[etype] = int(stats_events_seen.get(etype, 0)) + 1
		match etype:
			"window_title":
				var t := str(ev.get("title", ""))
				if not t.is_empty():
					DisplayServer.window_set_title(t)
			"graphic_effect":
				_handle_graphic_effect_event(ev)
			"play_audio":
				_handle_play_audio_event(ev)
			"stop_audio":
				_stop_audio_channel(int(ev.get("channel", -1)))
			"fade_out_audio":
				_start_audio_fade(int(ev.get("channel", -1)), int(ev.get("duration_ms", 500)))
			"update_audio_volume":
				var ch := int(ev.get("channel", -1))
				if ch >= 0 and ch < audio_players.size():
					var db := float(ev.get("volume_db", 0.0))
					# 保护正在淡出的声道不被实时音量同步打断，仅同步其基准起始音量
					if audio_fades.has(ch):
						audio_fades[ch]["start_db"] = db
					else:
						audio_players[ch].volume_db = db
			"update_audio_pan":
				_apply_channel_pan(int(ev.get("channel", -1)), float(ev.get("pan", 0.0)))
			"display_mode_changed":
				current_display_mode = int(ev.get("mode", 0))
				compute_stage_layout()
			_:
				pass


func _sync_all_views(force_all: bool) -> void:
	var dirty: Dictionary = engine.take_dirty_flags()
	var sum: Dictionary = engine.get_stage_summary()
	if not bool(sum.get("mounted", false)):
		return

	var new_mode := int(sum.get("display_mode", 0))
	var new_force_4x3 := bool(sum.get("should_force_4x3_fit", true))
	var new_in_rclick := bool(sum.get("in_rclick_menu", false))
	var layout_dirty := (new_mode != current_display_mode) or (new_force_4x3 != current_force_4x3) or force_all
	current_display_mode = new_mode
	current_force_4x3 = new_force_4x3
	current_in_rclick = new_in_rclick
	if layout_dirty:
		compute_stage_layout()

	if force_all:
		var saved_collapsed := bool(sum.get("sidebar_collapsed", false))
		sidebar_user_collapsed = saved_collapsed
		if current_display_mode != 1:
			sidebar_collapsed = saved_collapsed
			left_sidebar.visible = not saved_collapsed
			right_sidebar.visible = not saved_collapsed
			sidebar_toggle_btn.text = "» 快捷栏" if saved_collapsed else "« 隐藏栏"

	# 刷新快捷栏动态标签（单向反映 Rust 真相源）
	btn_auto.text = "自动:开" if bool(sum.get("auto_active", false)) else "自动:关"
	btn_skip.text = "快进:开" if bool(sum.get("skip_active", false)) else "快进:关"
	btn_mode.text = "画面:全屏" if current_display_mode == 1 else "画面:4:3"
	btn_unlock.text = "全解锁:开" if bool(sum.get("unlock_all_view", false)) else "全解锁:关"

	var backlog_vis := bool(sum.get("backlog_visible", false))
	var mb: Dictionary = sum.get("msgbox", {})
	var mb_active := bool(mb.get("active", false))
	_set_sidebar_modal_locked(mb_active or backlog_vis)

	if force_all or bool(dirty.get("layers", false)) or bool(dirty.get("message_box_hidden", false)):
		_refresh_layer_group(false, main_layer_slots, main_layer_keys)
		rclick_layer_root.visible = current_in_rclick
		if current_in_rclick:
			_refresh_layer_group(true, rclick_layer_slots, rclick_layer_keys)
		else:
			for i in range(rclick_layer_slots.size()):
				rclick_layer_slots[i].visible = false
				if not rclick_layer_keys[i].is_empty():
					_clear_slot_children(rclick_layer_slots[i])
					rclick_layer_keys[i] = ""

	if force_all or bool(dirty.get("backlog", false)):
		_refresh_backlog_overlay()

	if force_all or bool(dirty.get("messages", false)) or bool(dirty.get("message_box_hidden", false)) or bool(dirty.get("backlog", false)):
		_refresh_msg_windows(bool(sum.get("message_box_hidden", false)), backlog_vis)

	if force_all or bool(dirty.get("sys_buttons", false)) or bool(dirty.get("layers", false)) or bool(dirty.get("message_box_hidden", false)) or bool(dirty.get("clickable_map", false)) or bool(dirty.get("backlog", false)):
		_refresh_sys_buttons()

	if force_all or bool(dirty.get("clickable_map", false)) or bool(dirty.get("save_load_map", false)) or bool(dirty.get("layers", false)):
		_refresh_static_clickable_chips()
		_refresh_hover_highlight()
		_refresh_saveload_overlay()

	# 刷新 MsgBox 模态层
	msgbox_overlay.visible = mb_active
	if mb_active:
		msgbox_title_label.text = str(mb.get("title", "确认"))
		msgbox_body_label.text = str(mb.get("text", ""))

	# 刷新转场 Shader 进度
	var eff_active := bool(sum.get("effect_active", false))
	if eff_active and transition_active and transition_mat != null:
		transition_rect.visible = true
		transition_mat.set_shader_parameter("progress", float(sum.get("effect_progress", 1.0)))
	elif transition_active:
		transition_active = false
		transition_rect.visible = false


# ==================== 固定槽位渲染（含 ≤2048px 切片支持） ====================

func _clear_slot_children(slot: Control) -> void:
	for child in slot.get_children():
		if child is TextureRect:
			child.texture = null
		slot.remove_child(child)
		child.free()


func _make_image_texture_from_tile(tile: Dictionary) -> ImageTexture:
	var w := int(tile.get("width", 0))
	var h := int(tile.get("height", 0))
	var rgba: PackedByteArray = tile.get("rgba", PackedByteArray())
	if w <= 0 or h <= 0 or rgba.size() != w * h * 4:
		return null
	var img := Image.create_from_data(w, h, false, Image.FORMAT_RGBA8, rgba)
	return ImageTexture.create_from_image(img)


func _refresh_layer_group(is_rclick: bool, slots: Array[Control], keys: Array[String]) -> void:
	var layers: Array = engine.get_layers_state(is_rclick)
	for i in range(slots.size()):
		var slot := slots[i]
		if i >= layers.size():
			slot.visible = false
			continue
		var st: Dictionary = layers[i]
		var vis := bool(st.get("visible", false))
		slot.visible = vis
		if not vis:
			# 释放已隐藏槽位上残留的旧 GPU/CPU 纹理（热数据仍由 Rust 48 MiB LRU 秒级复用）
			if not keys[i].is_empty():
				_clear_slot_children(slot)
				keys[i] = ""
			continue
		slot.position = Vector2(float(st.get("x", 0)), float(st.get("y", 0)))
		var rkey := str(st.get("render_key", ""))
		if keys[i] != rkey:
			keys[i] = rkey
			_clear_slot_children(slot)
			var tiles: Array = engine.load_layer_tiles(
				str(st.get("image_name", "")),
				str(st.get("mask_name", "")),
				int(st.get("src_x", 0)),
				int(st.get("src_y", 0)),
				int(st.get("src_w", -1)),
				int(st.get("src_h", -1))
			)
			for t_v in tiles:
				var tile: Dictionary = t_v
				var tex := _make_image_texture_from_tile(tile)
				if tex == null:
					continue
				var tr := TextureRect.new()
				tr.position = Vector2(float(tile.get("origin_x", 0)), float(tile.get("origin_y", 0)))
				tr.texture = tex
				tr.stretch_mode = TextureRect.STRETCH_KEEP
				tr.mouse_filter = Control.MOUSE_FILTER_IGNORE
				slot.add_child(tr)


func _set_sidebar_modal_locked(locked: bool) -> void:
	_modal_locked = locked
	if is_instance_valid(sidebar_layer):
		sidebar_layer.visible = not locked
	for b in sidebar_buttons:
		if is_instance_valid(b):
			b.disabled = locked


func _trim_trailing_line_spaces(raw: String) -> String:
	var lines := raw.split("\n")
	for k in range(lines.size()):
		var s := lines[k]
		while s.ends_with(" ") or s.ends_with("\u3000") or s.ends_with("\t") or s.ends_with("\r"):
			s = s.left(s.length() - 1)
		lines[k] = s
	return "\n".join(lines)


func _refresh_msg_windows(msg_hidden: bool, backlog_vis: bool = false) -> void:
	msg_window_root.visible = (not msg_hidden) and (not current_in_rclick) and (not backlog_vis)
	var wins: Array = engine.get_msg_windows_state()
	var any_waiting := false
	for i in range(msg_window_labels.size()):
		var lbl := msg_window_labels[i]
		if i >= wins.size():
			lbl.visible = false
			continue
		var w: Dictionary = wins[i]
		var txt := _trim_trailing_line_spaces(str(w.get("visible_text", "")))
		lbl.visible = not txt.is_empty()
		if lbl.visible:
			lbl.text = txt
			var rx := float(w.get("inner_x", w.get("rect_x", 0)))
			var ry := float(w.get("inner_y", w.get("rect_y", 0)))
			var rw := float(w.get("inner_w", w.get("rect_w", LOGICAL_W)))
			var rh := float(w.get("inner_h", w.get("rect_h", LOGICAL_H)))
			if rw <= 0.0:
				rw = float(w.get("rect_w", LOGICAL_W))
			if rh <= 0.0:
				rh = float(w.get("rect_h", LOGICAL_H))
			lbl.position = Vector2(rx, ry)
			lbl.size = Vector2(maxf(rw, 64.0), maxf(rh, 32.0))
			var fsz := clampi(int(w.get("font_size", 24)), 12, 48)
			lbl.add_theme_font_size_override(&"font_size", fsz)
			lbl.add_theme_color_override(&"font_color", Color8(
				int(w.get("color_r", 255)),
				int(w.get("color_g", 255)),
				int(w.get("color_b", 255))
			))
			lbl.add_theme_color_override(&"font_shadow_color", Color8(
				int(w.get("shadow_r", 0)),
				int(w.get("shadow_g", 0)),
				int(w.get("shadow_b", 0)),
				220 if bool(w.get("shadow", true)) else 0
			))
			lbl.add_theme_constant_override(&"shadow_offset_x", int(w.get("shadow_ox", 1)))
			lbl.add_theme_constant_override(&"shadow_offset_y", int(w.get("shadow_oy", 1)))
			lbl.add_theme_constant_override(&"line_spacing", int(w.get("line_space", 0)))
			if bool(w.get("waiting_click", false)):
				any_waiting = true
	msg_wait_indicator.visible = any_waiting and msg_window_root.visible
	if msg_wait_indicator.visible:
		msg_wait_indicator.position = WAIT_INDICATOR_BASE_POS


func _refresh_sys_buttons() -> void:
	var info: Dictionary = engine.get_sys_buttons_state()
	var vis_global := bool(info.get("visible_global", false))
	sys_btn_layer_root.visible = vis_global
	if not vis_global:
		return
	var img_name := str(info.get("layer_image", ""))
	var mask_name := str(info.get("layer_mask", ""))
	var btns: Array = info.get("buttons", [])
	for i in range(sys_btn_slots.size()):
		var tr := sys_btn_slots[i]
		if i >= btns.size() or img_name.is_empty():
			tr.visible = false
			continue
		var b: Dictionary = btns[i]
		var vis := bool(b.get("visible", false)) and int(b.get("w", 0)) > 0 and int(b.get("h", 0)) > 0
		tr.visible = vis
		if not vis:
			continue
		tr.position = Vector2(float(b.get("x", 0)), float(b.get("y", 0)))
		var key := "%s|%s|%d,%d,%d,%d" % [
			img_name, mask_name,
			int(b.get("sx", 0)), int(b.get("sy", 0)),
			int(b.get("w", 0)), int(b.get("h", 0))
		]
		if sys_btn_keys[i] != key:
			sys_btn_keys[i] = key
			var tiles: Array = engine.load_layer_tiles(
				img_name, mask_name,
				int(b.get("sx", 0)), int(b.get("sy", 0)),
				int(b.get("w", 0)), int(b.get("h", 0))
			)
			tr.texture = _make_image_texture_from_tile(tiles[0]) if not tiles.is_empty() else null


func _refresh_static_clickable_chips() -> void:
	var st: Dictionary = engine.get_clickable_static_items()
	if not bool(st.get("active", false)):
		static_chip_root.visible = false
		if not static_chip_sig.is_empty():
			_clear_slot_children(static_chip_root)
			static_chip_sig = ""
		return
	var img_name := str(st.get("image_name", ""))
	var mask_name := str(st.get("mask_name", ""))
	var items: Array = st.get("items", [])
	var sig_parts: PackedStringArray = [img_name, mask_name]
	for it_v in items:
		var it: Dictionary = it_v
		sig_parts.append("%d:%d,%d,%d,%d,%d,%d" % [
			int(it.get("index", 0)),
			int(it.get("x", 0)), int(it.get("y", 0)),
			int(it.get("sx", 0)), int(it.get("sy", 0)),
			int(it.get("w", 0)), int(it.get("h", 0))
		])
	var sig := "|".join(sig_parts)
	static_chip_root.visible = true
	if static_chip_sig == sig:
		return
	static_chip_sig = sig
	_clear_slot_children(static_chip_root)
	for it_v in items:
		var it: Dictionary = it_v
		var tiles: Array = engine.load_layer_tiles(
			img_name, mask_name,
			int(it.get("sx", 0)), int(it.get("sy", 0)),
			int(it.get("w", 0)), int(it.get("h", 0))
		)
		for t_v in tiles:
			var tile: Dictionary = t_v
			var tex := _make_image_texture_from_tile(tile)
			if tex == null:
				continue
			var tr := TextureRect.new()
			tr.position = Vector2(
				float(it.get("x", 0)) + float(tile.get("origin_x", 0)),
				float(it.get("y", 0)) + float(tile.get("origin_y", 0))
			)
			tr.texture = tex
			tr.stretch_mode = TextureRect.STRETCH_KEEP
			tr.mouse_filter = Control.MOUSE_FILTER_IGNORE
			static_chip_root.add_child(tr)


func _apply_channel_pan(ch: int, pan: float) -> void:
	if ch < 0 or ch >= AUDIO_CHANNEL_COUNT:
		return
	var clamped := clampf(pan, -1.0, 1.0)
	if ch < channel_pans.size():
		channel_pans[ch] = clamped
	var bname := String(_channel_bus_name(ch))
	if bus_panner_effects.has(bname):
		var panner: AudioEffectPanner = bus_panner_effects[bname] as AudioEffectPanner
		if panner != null:
			panner.pan = clamped


func _refresh_hover_highlight() -> void:
	var h: Dictionary = engine.get_hover_highlight_state()
	if not bool(h.get("active", false)):
		hover_highlight_root.visible = false
		if not hover_highlight_key.is_empty():
			_clear_slot_children(hover_highlight_root)
			hover_highlight_key = ""
		return
	hover_highlight_root.visible = true
	hover_highlight_root.position = Vector2(float(h.get("x", 0)), float(h.get("y", 0)))
	var key := "%s|%s|%d,%d,%d,%d" % [
		str(h.get("image_name", "")),
		str(h.get("mask_name", "")),
		int(h.get("sx", 0)), int(h.get("sy", 0)),
		int(h.get("w", 0)), int(h.get("h", 0))
	]
	if hover_highlight_key != key:
		hover_highlight_key = key
		_clear_slot_children(hover_highlight_root)
		var tiles: Array = engine.load_layer_tiles(
			str(h.get("image_name", "")),
			str(h.get("mask_name", "")),
			int(h.get("sx", 0)), int(h.get("sy", 0)),
			int(h.get("w", 0)), int(h.get("h", 0))
		)
		for t_v in tiles:
			var tile: Dictionary = t_v
			var tex := _make_image_texture_from_tile(tile)
			if tex == null:
				continue
			var tr := TextureRect.new()
			tr.position = Vector2(float(tile.get("origin_x", 0)), float(tile.get("origin_y", 0)))
			tr.texture = tex
			tr.stretch_mode = TextureRect.STRETCH_KEEP
			tr.mouse_filter = Control.MOUSE_FILTER_IGNORE
			hover_highlight_root.add_child(tr)


func _refresh_saveload_overlay() -> void:
	var sl: Dictionary = engine.get_saveload_ui_state()
	var active := bool(sl.get("active", false))
	saveload_overlay.visible = active
	if not active:
		for p in saveload_slot_panels:
			p.visible = false
		return
	var items: Array = sl.get("items", [])
	var pool_i := 0
	for it_v in items:
		var it: Dictionary = it_v
		if not bool(it.get("is_slot", false)):
			continue
		if pool_i >= saveload_slot_panels.size():
			break
		var panel := saveload_slot_panels[pool_i]
		var lbl := saveload_slot_labels[pool_i]
		panel.visible = true
		panel.position = Vector2(float(it.get("x", 0)), float(it.get("y", 0)))
		panel.size = Vector2(maxf(float(it.get("w", 180)), 80.0), maxf(float(it.get("h", 48)), 32.0))
		var hovered := bool(it.get("hovered", false)) and bool(it.get("enabled", false))
		panel.add_theme_stylebox_override(&"panel", saveload_slot_style_hover if hovered else saveload_slot_style_normal)
		var slot_idx := int(it.get("slot_index", 0)) + 1
		if bool(it.get("exists", false)):
			lbl.add_theme_color_override(&"font_color", Color(1.0, 0.98, 0.92, 1.0))
			lbl.text = "No.%02d %s\n%s" % [slot_idx, str(it.get("timestamp", "")), str(it.get("summary_text", ""))]
		else:
			lbl.add_theme_color_override(&"font_color", Color(0.76, 0.78, 0.84, 0.90))
			lbl.text = "No.%02d  ---- 空槽 ----" % slot_idx
		pool_i += 1
	for rest in range(pool_i, saveload_slot_panels.size()):
		saveload_slot_panels[rest].visible = false


func _scroll_backlog_to_bottom() -> void:
	if not is_instance_valid(backlog_scroll) or not backlog_overlay.visible:
		return
	var vbar := backlog_scroll.get_v_scroll_bar()
	if vbar != null:
		backlog_scroll.scroll_vertical = int(ceil(vbar.max_value))


func _refresh_backlog_overlay() -> void:
	var bl: Dictionary = engine.get_backlog_state()
	var vis := bool(bl.get("visible", false))
	backlog_overlay.visible = vis
	if not vis:
		return
	# 尝试复用原版 _BackLog 底图纹理（叠加于 0.97 不透明底板之上）
	var bg_img := str(bl.get("bg_image", ""))
	if bg_img.is_empty():
		bg_img = "_BackLog"
	var bg_mask := str(bl.get("bg_mask", ""))
	var bkey := "%s|%s" % [bg_img, bg_mask]
	if is_instance_valid(backlog_bg_rect) and backlog_bg_key != bkey:
		backlog_bg_key = bkey
		var tiles: Array = engine.load_layer_tiles(bg_img, bg_mask, 0, 0, -1, -1)
		backlog_bg_rect.texture = _make_image_texture_from_tile(tiles[0]) if not tiles.is_empty() else null

	for c in backlog_list.get_children():
		c.queue_free()
	var entries: Array = bl.get("entries", [])
	for e_v in entries:
		var e: Dictionary = e_v
		var row := HBoxContainer.new()
		row.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		var idx := int(e.get("index", 0))
		if bool(e.get("has_voice", false)):
			var vbtn := Button.new()
			vbtn.text = "语音"
			vbtn.custom_minimum_size = Vector2(56, 30)
			vbtn.pressed.connect(func() -> void:
				if engine != null:
					engine.replay_backlog_entry(idx)
			)
			row.add_child(vbtn)
		var lbl := Label.new()
		lbl.text = str(e.get("text", ""))
		lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		lbl.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
		if font_cnjp != null:
			lbl.add_theme_font_override(&"font", font_cnjp)
		lbl.add_theme_font_size_override(&"font_size", 18)
		row.add_child(lbl)
		backlog_list.add_child(row)
	call_deferred("_scroll_backlog_to_bottom")


func _capture_stage_snapshot_800x600() -> Image:
	var dst := Image.create(int(LOGICAL_W), int(LOGICAL_H), false, Image.FORMAT_RGBA8)
	dst.fill(Color.BLACK)
	var vp_tex := get_viewport().get_texture()
	if vp_tex == null or stage_scale.x <= 0.0001 or stage_scale.y <= 0.0001:
		return dst

	# 16:9 拉伸全屏模式（侧边栏与舞台区域重叠）时临时隐藏侧边栏重绘一帧再截，避免转场快照截入侧边栏双影
	var use_stretch := (current_display_mode == 1)
	var hid_sidebar := false
	if use_stretch and is_instance_valid(sidebar_layer) and sidebar_layer.visible:
		sidebar_layer.visible = false
		hid_sidebar = true
		RenderingServer.force_draw()
	var captured := vp_tex.get_image()
	if hid_sidebar and is_instance_valid(sidebar_layer):
		sidebar_layer.visible = not _modal_locked
	if captured == null or captured.get_width() <= 0 or captured.get_height() <= 0:
		return dst

	var vp_size := get_viewport_rect().size
	if vp_size.x <= 1.0 or vp_size.y <= 1.0:
		return dst

	# 计算 stage_root 与当前视口的精确可见交集矩形（彻底剔除左右黑边与侧边栏）
	var stage_rect := Rect2(stage_origin, Vector2(LOGICAL_W * stage_scale.x, LOGICAL_H * stage_scale.y))
	var vp_rect := Rect2(Vector2.ZERO, vp_size)
	var inter := stage_rect.intersection(vp_rect)
	if inter.size.x <= 1.0 or inter.size.y <= 1.0:
		return dst

	# 逻辑视口坐标 -> 物理帧缓冲像素坐标（兼容任意 DPI / 窗口缩放）
	var sx_ratio := float(captured.get_width()) / vp_size.x
	var sy_ratio := float(captured.get_height()) / vp_size.y
	var rx := clampi(int(round(inter.position.x * sx_ratio)), 0, captured.get_width() - 1)
	var ry := clampi(int(round(inter.position.y * sy_ratio)), 0, captured.get_height() - 1)
	var rw := clampi(int(round(inter.size.x * sx_ratio)), 1, captured.get_width() - rx)
	var rh := clampi(int(round(inter.size.y * sy_ratio)), 1, captured.get_height() - ry)

	var crop := captured.get_region(Rect2i(rx, ry, rw, rh))
	if crop == null or crop.get_width() <= 0 or crop.get_height() <= 0:
		return dst
	if crop.get_format() != Image.FORMAT_RGBA8:
		crop.convert(Image.FORMAT_RGBA8)

	# 交集区域按双轴缩放映射回 800x600 舞台局部坐标
	var dx := clampi(int(round((inter.position.x - stage_origin.x) / stage_scale.x)), 0, int(LOGICAL_W) - 1)
	var dy := clampi(int(round((inter.position.y - stage_origin.y) / stage_scale.y)), 0, int(LOGICAL_H) - 1)
	var dw := clampi(int(round(inter.size.x / stage_scale.x)), 1, int(LOGICAL_W) - dx)
	var dh := clampi(int(round(inter.size.y / stage_scale.y)), 1, int(LOGICAL_H) - dy)

	if crop.get_width() != dw or crop.get_height() != dh:
		crop.resize(dw, dh, Image.INTERPOLATE_BILINEAR)
	dst.blit_rect(crop, Rect2i(0, 0, dw, dh), Vector2i(dx, dy))
	return dst


func _handle_graphic_effect_event(ev: Dictionary) -> void:
	var mode := str(ev.get("mode", "immediate"))
	if mode == "immediate" or transition_mat == null:
		transition_active = false
		transition_rect.visible = false
		return

	# 仅截取 stage_root 对应的 800x600 舞台区域作为转场旧画面，彻底剔除 16:9 黑边与侧边栏（防止转场瞬间画面被挤窄）
	var old_img: Image = _capture_stage_snapshot_800x600()
	last_stage_snapshot_tex = ImageTexture.create_from_image(old_img)
	transition_rect.position = Vector2.ZERO
	transition_rect.size = Vector2(LOGICAL_W, LOGICAL_H)
	transition_rect.texture = last_stage_snapshot_tex
	transition_mat.set_shader_parameter("progress", 0.0)

	if mode == "rule_mask":
		var mask_layer := int(ev.get("mask_layer", -1))
		var rdata: Dictionary = engine.load_rule_mask_image(mask_layer)
		if bool(rdata.get("ok", false)):
			var rtex := _make_image_texture_from_tile(rdata)
			transition_mat.set_shader_parameter("mode", 1)
			transition_mat.set_shader_parameter("rule_tex", rtex)
		else:
			transition_mat.set_shader_parameter("mode", 0)
	else:
		transition_mat.set_shader_parameter("mode", 0)

	transition_active = true
	transition_rect.visible = true


# ==================== 4-Bus 音频系统 ====================

func _handle_play_audio_event(ev: Dictionary) -> void:
	var ch := int(ev.get("channel", -1))
	if ch < 0 or ch >= audio_players.size():
		return
	var aname := str(ev.get("name", ""))
	var looping := bool(ev.get("looping", false))
	var ext_stream := bool(ev.get("external_stream", false))
	var vol_db := float(ev.get("volume_db", 0.0))
	var pan := float(ev.get("pan", 0.0))
	var bus := str(ev.get("bus", _channel_bus_name(ch)))

	audio_fades.erase(ch)
	var player := audio_players[ch]
	player.stop()
	player.stream = null
	player.bus = StringName(bus)
	player.volume_db = vol_db
	_apply_channel_pan(ch, pan)

	var payload: Dictionary = engine.load_audio_payload(ch, aname, ext_stream)
	if not bool(payload.get("ok", false)):
		return

	var kind := str(payload.get("kind", ""))
	var stream: AudioStream = null
	if kind == "ogg":
		var raw_ogg: PackedByteArray = payload.get("bytes", PackedByteArray())
		var ogg := AudioStreamOggVorbis.load_from_buffer(raw_ogg)
		if ogg != null:
			ogg.loop = looping
			stream = ogg
	elif kind == "pcm16":
		var pcm_bytes: PackedByteArray = payload.get("bytes", PackedByteArray())
		var sr := int(payload.get("sample_rate", 44100))
		var nch := int(payload.get("channels", 1))
		var wav := AudioStreamWAV.new()
		wav.format = AudioStreamWAV.FORMAT_16_BITS
		wav.mix_rate = sr
		wav.stereo = (nch >= 2)
		wav.data = pcm_bytes
		if looping:
			wav.loop_mode = AudioStreamWAV.LOOP_FORWARD
			wav.loop_begin = 0
			var bytes_per_frame := 2 * maxi(nch, 1)
			wav.loop_end = int(pcm_bytes.size() / bytes_per_frame)
		else:
			wav.loop_mode = AudioStreamWAV.LOOP_DISABLED
		stream = wav

	if stream != null:
		player.stream = stream
		player.play()
		stats_audio_played.append({
			"channel": ch,
			"bus": bus,
			"name": aname,
			"kind": kind,
			"looping": looping,
			"volume_db": vol_db,
		})


func _stop_audio_channel(ch: int) -> void:
	if ch < 0 or ch >= audio_players.size():
		return
	audio_fades.erase(ch)
	audio_players[ch].stop()
	audio_players[ch].stream = null
	# 停播与读档统一归零该声道对应 Bus 级 AudioEffectPanner，防止声像偏移残留
	_apply_channel_pan(ch, 0.0)


func _start_audio_fade(ch: int, duration_ms: int) -> void:
	if ch < 0 or ch >= audio_players.size():
		return
	var dur := maxf(float(duration_ms) / 1000.0, 0.05)
	audio_fades[ch] = {
		"elapsed": 0.0,
		"duration": dur,
		"start_db": audio_players[ch].volume_db,
	}


func _tick_audio_fades(delta: float) -> void:
	if audio_fades.is_empty():
		return
	var done: Array[int] = []
	for ch_v in audio_fades.keys():
		var ch := int(ch_v)
		var f: Dictionary = audio_fades[ch]
		var el := float(f["elapsed"]) + delta
		var dur := float(f["duration"])
		f["elapsed"] = el
		var t := clampf(el / dur, 0.0, 1.0)
		audio_players[ch].volume_db = lerpf(float(f["start_db"]), -80.0, t)
		if t >= 1.0:
			done.append(ch)
	for ch in done:
		_stop_audio_channel(ch)


func _on_audio_channel_finished(ch: int) -> void:
	# 语音声道 (ch 3) 播完立即清零释放内存；非循环 SE 同理断开流引用
	if ch == 3:
		audio_players[ch].stream = null
	if engine != null and is_mounted:
		engine.notify_audio_finished(ch)


# ==================== 双轨触控与防穿透输入 ====================

func _check_long_press_skip() -> void:
	if not is_mounted or engine == null:
		return
	if active_touches.size() == 1 and not multi_touch_seen and not long_press_skip_active:
		var only_key: Variant = active_touches.keys()[0]
		var info: Dictionary = active_touches[only_key]
		var dist := (info["pos"] as Vector2).distance_to(info["start_pos"] as Vector2)
		if dist < TAP_MAX_MOVE_PX and (Time.get_ticks_msec() - int(info["start_ms"])) >= LONG_PRESS_MS:
			long_press_skip_active = true
			engine.set_skip_active(true)


func _unhandled_input(event: InputEvent) -> void:
	if not is_mounted or engine == null:
		return
	if missing_asset_overlay.visible:
		return

	# 1. 移动端多指触控手势
	if event is InputEventScreenTouch:
		var te := event as InputEventScreenTouch
		if te.pressed:
			if _is_point_in_visible_sidebar(te.position):
				return
			active_touches[te.index] = {
				"start_pos": te.position,
				"pos": te.position,
				"start_ms": Time.get_ticks_msec(),
			}
			if active_touches.size() >= 2:
				multi_touch_seen = true
				multi_touch_start_ms = Time.get_ticks_msec()
				multi_touch_max_move = 0.0
				if long_press_skip_active:
					long_press_skip_active = false
					engine.set_skip_active(false)
		else:
			var info: Dictionary = active_touches.get(te.index, {})
			active_touches.erase(te.index)
			if long_press_skip_active:
				if active_touches.is_empty():
					long_press_skip_active = false
					engine.set_skip_active(false)
				return
			if multi_touch_seen:
				if active_touches.is_empty():
					var elapsed := Time.get_ticks_msec() - multi_touch_start_ms
					multi_touch_seen = false
					if elapsed <= 450 and multi_touch_max_move <= 36.0:
						engine.submit_rclick()
				return
			if not info.is_empty():
				var start_pos: Vector2 = info["start_pos"] as Vector2
				var delta_v := te.position - start_pos
				var vh := maxf(get_viewport_rect().size.y, 1.0)
				var dpi_scale := maxf(1.0, DisplayServer.screen_get_scale())
				# 上滑手势避开底部 48pt iOS 控制中心/Home 指示条触发区
				if delta_v.y <= -SWIPE_UP_MIN_DY and absf(delta_v.x) < absf(delta_v.y) * 0.75 and start_pos.y <= vh - 48.0 * dpi_scale:
					engine.open_backlog_shortcut()
				elif delta_v.length() <= TAP_MAX_MOVE_PX:
					_dispatch_stage_tap(te.position)
			# 触屏抬指即时复位 hover (sx+2w)，彻底避免移动端按钮高亮粘连
			if active_touches.is_empty():
				engine.update_logical_hover(-1, -1)
		get_viewport().set_input_as_handled()
		return

	if event is InputEventScreenDrag:
		var de := event as InputEventScreenDrag
		if active_touches.has(de.index):
			var info: Dictionary = active_touches[de.index]
			info["pos"] = de.position
			var dist := de.position.distance_to(info["start_pos"] as Vector2)
			if multi_touch_seen:
				multi_touch_max_move = maxf(multi_touch_max_move, dist)
		return

	# 2. Windows 鼠标/键鼠 1:1 联调输入（严格过滤触摸模拟的鼠标事件防移动端双击跳两句）
	if event is InputEventMouseMotion:
		if event.device == InputEvent.DEVICE_ID_EMULATION:
			return
		var mm := event as InputEventMouseMotion
		if not _is_point_in_visible_sidebar(mm.position):
			var lpos := screen_to_logical(mm.position)
			if lpos.x >= 0:
				engine.update_logical_hover(lpos.x, lpos.y)
		return

	if event is InputEventMouseButton:
		if event.device == InputEvent.DEVICE_ID_EMULATION:
			return
		var mb := event as InputEventMouseButton
		if not mb.pressed:
			return
		# 双保险防穿透：若落在任何可见快捷栏内绝不触发底层舞台
		if _is_point_in_visible_sidebar(mb.position):
			return
		match mb.button_index:
			MOUSE_BUTTON_LEFT:
				_dispatch_stage_tap(mb.position)
				get_viewport().set_input_as_handled()
			MOUSE_BUTTON_RIGHT:
				engine.submit_rclick()
				get_viewport().set_input_as_handled()
			MOUSE_BUTTON_WHEEL_UP:
				var sum: Dictionary = engine.get_stage_summary()
				if bool(sum.get("backlog_visible", false)):
					engine.scroll_backlog(-1)
				else:
					engine.open_backlog_shortcut()
				get_viewport().set_input_as_handled()
			MOUSE_BUTTON_WHEEL_DOWN:
				var sum2: Dictionary = engine.get_stage_summary()
				if bool(sum2.get("backlog_visible", false)):
					engine.scroll_backlog(1)
				get_viewport().set_input_as_handled()
		return

	if event is InputEventKey:
		var ke := event as InputEventKey
		if ke.pressed and not ke.echo:
			if ke.keycode == KEY_ESCAPE:
				engine.submit_rclick()
				get_viewport().set_input_as_handled()
			elif ke.keycode == KEY_SPACE or ke.keycode == KEY_ENTER:
				engine.submit_click()
				get_viewport().set_input_as_handled()
			elif ke.keycode == KEY_CTRL:
				engine.set_skip_active(true)
				get_viewport().set_input_as_handled()
		elif not ke.pressed and ke.keycode == KEY_CTRL:
			engine.set_skip_active(false)
			get_viewport().set_input_as_handled()


func _dispatch_stage_tap(screen_pos: Vector2) -> bool:
	var lpos := screen_to_logical(screen_pos)
	if lpos.x < 0 or lpos.y < 0:
		return false
	stats_stage_taps += 1
	return bool(engine.submit_logical_tap(lpos.x, lpos.y))
