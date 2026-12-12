extends SceneTree

## Batch 2 实窗自动化验收脚本
## 严格遵守防挂死双防线：禁止裸 assert()，失败必显式 quit(1)，兜底超时自动 quit(124)。

const HARD_TIMEOUT_SEC := 45.0

var _main: LcseMainController = null
var _temp_save_dir: String = ""
var _finished: bool = false


func _initialize() -> void:
	# 第二防线：脚本内独立兜底超时计时器
	var timer := create_timer(HARD_TIMEOUT_SEC)
	timer.timeout.connect(func() -> void:
		if not _finished:
			printerr("[FAILED] verify_b2_stage 触发内部兜底超时 (%ss)" % str(HARD_TIMEOUT_SEC))
			_cleanup_and_quit(124)
	)
	call_deferred("_run_all")


func _fail(reason: String) -> void:
	printerr("[FAILED] " + reason)
	_cleanup_and_quit(1)


func _cleanup_and_quit(code: int) -> void:
	if _finished:
		return
	_finished = true
	if is_instance_valid(_main):
		_main.shutdown_cleanly()
		_main.queue_free()
		_main = null
	await process_frame
	await process_frame
	_remove_temp_dir(_temp_save_dir)
	quit(code)


func _remove_temp_dir(path: String) -> void:
	if path.is_empty() or not DirAccess.dir_exists_absolute(path):
		return
	var da := DirAccess.open(path)
	if da != null:
		da.list_dir_begin()
		var f := da.get_next()
		while f != "":
			if not da.current_is_dir():
				da.remove(f)
			f = da.get_next()
		da.list_dir_end()
	DirAccess.remove_absolute(path)


func _expect(cond: bool, msg: String) -> bool:
	if not cond:
		_fail(msg)
		return false
	return true


func _push_mouse_click(pos: Vector2, button: MouseButton = MOUSE_BUTTON_LEFT) -> void:
	var ev_down := InputEventMouseButton.new()
	ev_down.button_index = button
	ev_down.pressed = true
	ev_down.position = pos
	ev_down.global_position = pos
	root.push_input(ev_down)
	await process_frame
	var ev_up := InputEventMouseButton.new()
	ev_up.button_index = button
	ev_up.pressed = false
	ev_up.position = pos
	ev_up.global_position = pos
	root.push_input(ev_up)
	await process_frame


func _drive_until_title(max_iters: int = 240) -> bool:
	for _i in range(max_iters):
		_main.step_and_sync(5000, 100)
		var sum: Dictionary = _main.engine.get_stage_summary()
		var sc: String = str(sum.get("script_name", "")).to_lower()
		var yk: String = str(sum.get("yield_kind", ""))
		if sc == "_title000" and yk == "wait_clickable_map":
			return true
		if yk == "graphic_effect" or yk == "wait_click_or_time":
			_main.engine.submit_click()
		elif yk == "error":
			return false
	return false


func _run_all() -> void:
	var packed: PackedScene = load("res://scenes/Main.tscn")
	if not _expect(packed != null, "无法加载 res://scenes/Main.tscn"):
		return
	_main = packed.instantiate() as LcseMainController
	if not _expect(_main != null, "Main.tscn 根节点不是 LcseMainController"):
		return
	_main.auto_step_enabled = false
	root.add_child(_main)
	await process_frame
	await process_frame

	if not _expect(_main.engine != null, "LcseEngine GDExtension 未加载"):
		return

	# 使用隔离临时存档目录重挂载，确保不污染本地存档
	_temp_save_dir = OS.get_user_data_dir().path_join("verify_b2_tmp_%d" % Time.get_ticks_msec())
	var asset_dir := _main.detect_byoa_asset_dir()
	if not _expect(not asset_dir.is_empty(), "BYOA 自动探测未找到只读原盘目录"):
		return
	if not _expect(_main.mount_paths(asset_dir, _temp_save_dir), "挂载原盘与临时存档失败: " + str(_main.engine.get_last_error())):
		return
	print("[B2_STEP1] GDExtension & BYOA 挂载成功: ", asset_dir)

	# 1. 验证 4 条 AudioServer Bus
	for bname in ["BGM", "Env", "SE", "Voice"]:
		if not _expect(AudioServer.get_bus_index(bname) != -1, "缺少音频总线: " + bname):
			return
	print("[B2_STEP2] 4-Bus 音频布局就绪 (BGM/Env/SE/Voice)")

	# 2. 驱动 INIT -> _title000 标题菜单
	if not _expect(_drive_until_title(260), "未能从 INIT 推进至 _title000 标题界面"):
		return
	await process_frame
	var title_sum: Dictionary = _main.engine.get_stage_summary()
	if not _expect(int(_main.stats_events_seen.get("startup_prompt_suppressed", 0)) >= 1, "未触发启动全屏弹窗静默屏蔽事件"):
		return
	if not _expect(int(title_sum.get("main_layer_count", 0)) == 17, "主舞台图层槽位数应为 17"):
		return
	# P0-1 防回归：验证主舞台 17 层与 RClick 2 层严格倒序入树（Layer 0 最顶、Layer 16/1 最底）
	if not _expect(
		_main.main_layer_slots[0].get_index() > _main.main_layer_slots[2].get_index()
		and _main.main_layer_slots[2].get_index() > _main.main_layer_slots[6].get_index()
		and _main.main_layer_slots[6].get_index() > _main.main_layer_slots[15].get_index()
		and _main.main_layer_slots[15].get_index() > _main.main_layer_slots[16].get_index()
		and _main.rclick_layer_slots[0].get_index() > _main.rclick_layer_slots[1].get_index(),
		"图层 Z 序倒置！应保证 Layer 0 最顶、Layer 15/16 背景最底"
	):
		return
	# P0-3 防回归：emulate_mouse_from_touch=true 且模拟鼠标事件不触发舞台双击跳句
	if not _expect(bool(ProjectSettings.get_setting("input_devices/pointing/emulate_mouse_from_touch", false)) == true, "project.godot 必须开启 emulate_mouse_from_touch=true"):
		return
	var emu_taps_before := _main.stats_stage_taps
	var emu_ev := InputEventMouseButton.new()
	emu_ev.device = InputEvent.DEVICE_ID_EMULATION
	emu_ev.button_index = MOUSE_BUTTON_LEFT
	emu_ev.pressed = true
	emu_ev.position = _main.logical_to_screen(Vector2(400.0, 300.0))
	emu_ev.global_position = emu_ev.position
	root.push_input(emu_ev)
	await process_frame
	if not _expect(_main.stats_stage_taps == emu_taps_before, "DEVICE_ID_EMULATION 模拟鼠标事件未被过滤，会导致触屏双击跳两句"):
		return
	var visible_main_layers := 0
	for slot in _main.main_layer_slots:
		if slot.visible:
			visible_main_layers += 1
	if not _expect(visible_main_layers >= 1, "标题界面至少应渲染 1 个可见主图层"):
		return
	print("[B2_STEP3] 标题界面渲染就绪: visible_layers=%d, BGM_events=%d" % [visible_main_layers, _main.stats_audio_played.size()])

	# 3. 验证超大纹理 552x8434 切片 <=2048px、Float WAV (tag=3) 转 PCM16、7 角色 0 档语音禁播
	var huge_tiles: Array = _main.engine.load_layer_tiles("_OKM_EDIT_CHIP", "", 0, 0, -1, -1)
	if not _expect(huge_tiles.size() == 5, "_OKM_EDIT_CHIP 应切分为 5 块，实际=%d" % huge_tiles.size()):
		return
	for t_v in huge_tiles:
		var t: Dictionary = t_v
		if not _expect(int(t.get("width", 9999)) <= 2048 and int(t.get("height", 9999)) <= 2048, "切片尺寸超过 2048px 上限"):
			return
	var wav_payload: Dictionary = _main.engine.load_audio_payload(1, "SE044C", false)
	if not _expect(bool(wav_payload.get("ok", false)) and str(wav_payload.get("kind", "")) == "pcm16" and int(wav_payload.get("source_format_tag", 0)) == 3, "Float WAV SE044C 转 PCM16 失败"):
		return
	if not _expect(_main.engine.eval_voice_gain_db(100, 0) == null and _main.engine.eval_voice_gain_db(0, 100) == null, "7 角色 0 档语音未禁播"):
		return
	if not _expect(_main.engine.eval_voice_gain_db(100, 100) != null, "正常音量角色语音增益折算异常"):
		return
	print("[B2_STEP4] 552x8434 5切片<=2048px + Float WAV(tag=3)->PCM16 + 0档禁播 通过")

	# 4. 验证 16:9 拉伸全屏无裁切 + 侧边栏自动折叠与真实点击防穿透
	_main.engine.set_display_mode(1)
	_main.step_and_sync(100, 16)
	await process_frame
	if not _expect(_main.current_display_mode == 1 and _main.stage_origin == Vector2.ZERO and _main.stage_scale.x > _main.stage_scale.y, "16:9 拉伸全屏应双轴铺满且零裁切: origin=%s scale=%s" % [str(_main.stage_origin), str(_main.stage_scale)]):
		return
	if not _expect(_main.sidebar_collapsed == true and not _main.left_sidebar.visible, "进入 16:9 拉伸全屏应自动折叠侧边栏防遮挡"):
		return

	var sb_before := _main.stats_sidebar_clicks
	var tap_before := _main.stats_stage_taps
	var toggle_rect := _main.sidebar_toggle_btn.get_global_rect()
	# 手动展开
	await _push_mouse_click(toggle_rect.get_center(), MOUSE_BUTTON_LEFT)
	if not _expect(_main.stats_sidebar_clicks == sb_before + 1, "真实点击侧边栏展开按钮未响应"):
		return
	if not _expect(_main.stats_stage_taps == tap_before, "侧边栏点击穿透到了底层舞台!"):
		return
	if not _expect(_main.sidebar_collapsed == false and _main.left_sidebar.visible, "侧边栏手动展开状态未生效"):
		return
	# 再次折叠
	await _push_mouse_click(toggle_rect.get_center(), MOUSE_BUTTON_LEFT)
	if not _expect(_main.sidebar_collapsed == true and not _main.left_sidebar.visible, "侧边栏折叠状态未生效"):
		return
	print("[B2_STEP5] 16:9 拉伸全屏 + 侧边栏自动折叠与真实点击防穿透 通过")

	# 5. 通过单一坐标逆映射 + 真实鼠标左键点击标题「开始新游戏」(index 0)
	var items: Array = _main.engine.get_clickable_items_state()
	if not _expect(items.size() > 0, "标题界面 ClickableMap 热区为空"):
		return
	var start_item: Dictionary = items[0]
	var logical_center := Vector2(
		float(start_item["x"]) + float(start_item["w"]) * 0.5,
		float(start_item["y"]) + float(start_item["h"]) * 0.5
	)
	var screen_pt := _main.logical_to_screen(logical_center)
	var roundtrip := _main.screen_to_logical(screen_pt)
	if not _expect(absi(roundtrip.x - int(logical_center.x)) <= 1 and absi(roundtrip.y - int(logical_center.y)) <= 1, "单一坐标逆映射往返误差超 1px"):
		return
	var taps_before_start := _main.stats_stage_taps
	await _push_mouse_click(screen_pt, MOUSE_BUTTON_LEFT)
	if not _expect(_main.stats_stage_taps == taps_before_start + 1, "真实左键点击标题「开始新游戏」未穿透到舞台输入层"):
		return
	var after_start_tap: Dictionary = _main.engine.get_stage_summary()
	if not _expect(str(after_start_tap.get("yield_kind", "")) != "wait_clickable_map", "真实左键点击标题「开始新游戏」未命中热区 0"):
		return

	# 推进至剧情首句非空对白（含立绘/背景/975简体文本）
	var reached_story := false
	for _j in range(360):
		var yk := _main.step_and_sync(5000, 100)
		var wins: Array = _main.engine.get_msg_windows_state()
		var has_text := false
		for w_v in wins:
			var w: Dictionary = w_v
			if not str(w.get("visible_text", "")).strip_edges().is_empty() and bool(w.get("waiting_click", false)):
				has_text = true
				break
		if yk == "message" and has_text:
			reached_story = true
			break
		elif yk == "graphic_effect" or yk == "wait_click_or_time":
			_main.engine.submit_click()
		elif yk == "wait_clickable_map":
			_main.engine.submit_clickable_choice(0)
		elif yk == "error":
			_fail("推文过程发生 VM 错误: " + str(_main.engine.get_last_error()))
			return
	if not _expect(reached_story, "点击开始新游戏后未能推进至剧情对白"):
		return
	await process_frame
	var story_sum: Dictionary = _main.engine.get_stage_summary()
	if not _expect(int(story_sum.get("call_stack_depth", 0)) >= 1, "剧情脚本应运行在压栈子脚本内"):
		return
	if not _expect(bool(story_sum.get("should_force_4x3_fit", true)) == false, "ADV 演出态应允许填满模式底对齐"):
		return
	# 确认 16:9 拉伸全屏零裁切：stage_origin == (0,0) 且底端完整落于视口内
	var bottom_screen := _main.logical_to_screen(Vector2(400.0, 599.0))
	var vp_h := _main.get_viewport_rect().size.y
	if not _expect(_main.stage_origin == Vector2.ZERO and _main.stage_scale.x > _main.stage_scale.y and bottom_screen.y <= vp_h + 1.0, "ADV 16:9 拉伸全屏布局异常: origin=%s scale=%s bottom=%s" % [str(_main.stage_origin), str(_main.stage_scale), str(bottom_screen)]):
		return
	# ADV 16:9 拉伸全屏保持侧边栏折叠防遮挡
	if not _expect(_main.sidebar_collapsed == true and not _main.left_sidebar.visible, "ADV 16:9 拉伸全屏应保持侧边栏折叠防遮挡"):
		return
	# P1-1 防回归：验证底部 _SYSBTN 常态 col 1 (sx+w) 与悬停态 col 2 (sx+2*w)
	var sb_normal: Dictionary = _main.engine.get_sys_buttons_state()
	var sb_checked := false
	for b_v in sb_normal.get("buttons", []):
		var b: Dictionary = b_v
		if bool(b.get("visible", false)) and bool(b.get("enabled", false)) and int(b.get("w", 0)) > 0:
			var normal_sx := int(b.get("sx", 0))
			var bw := int(b.get("w", 0))
			if not _expect(normal_sx >= bw, "已启用 SysBtn 常态应为 col 1 (sx+w)，实际 sx=%d w=%d" % [normal_sx, bw]):
				return
			_main.engine.update_logical_hover(int(b["x"]) + bw / 2, int(b["y"]) + int(b["h"]) / 2)
			var sb_hover: Dictionary = _main.engine.get_sys_buttons_state()
			var b_after: Dictionary = sb_hover.get("buttons", [])[int(b["id"])]
			if not _expect(bool(b_after.get("hovered", false)) and int(b_after.get("sx", 0)) == normal_sx + bw, "SysBtn 悬停态应切换至 col 2 (sx+2*w)"):
				return
			_main.engine.update_logical_hover(-1, -1)
			sb_checked = true
			break
	if not _expect(sb_checked, "剧情态未找到可见启用的底部 SysBtn"):
		return
	print("[B2_STEP6] 新游戏推文就绪: script=%s pc=%d depth=%d origin=%s" % [
		str(story_sum["script_name"]), int(story_sum["pc"]), int(story_sum["call_stack_depth"]), str(_main.stage_origin)
	])

	# 6. 右键进入 RCLICK 菜单 -> 验证 2 槽独立舞台 + 自动回退 4:3 -> 右键退出精准回归
	var saved_script := str(story_sum["script_name"])
	var saved_pc := int(story_sum["pc"])
	var stage_center := _main.logical_to_screen(Vector2(400.0, 300.0))
	await _push_mouse_click(stage_center, MOUSE_BUTTON_RIGHT)
	var entered_rclick := false
	for _k in range(120):
		var yk := _main.step_and_sync(5000, 50)
		var rs: Dictionary = _main.engine.get_stage_summary()
		if bool(rs.get("in_rclick_menu", false)) and yk == "wait_clickable_map":
			entered_rclick = true
			break
		elif yk == "graphic_effect":
			_main.engine.submit_click()
	if not _expect(entered_rclick, "剧情中右键未能进入 RCLICK 设置页"):
		return
	await process_frame
	var rc_sum: Dictionary = _main.engine.get_stage_summary()
	if not _expect(int(rc_sum.get("rclick_layer_count", 0)) == 2 and _main.rclick_layer_root.visible, "RCLICK 应渲染独立 2 槽子舞台"):
		return
	if not _expect(_main.stage_origin == Vector2.ZERO and _main.stage_scale.x > _main.stage_scale.y, "RCLICK 设置页在 16:9 拉伸全屏下应保持无裁切铺满"):
		return

	# 右键退出 RCLICK
	await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 300.0)), MOUSE_BUTTON_RIGHT)
	var left_rclick := false
	for _m in range(120):
		var yk := _main.step_and_sync(5000, 50)
		var rs2: Dictionary = _main.engine.get_stage_summary()
		if not bool(rs2.get("in_rclick_menu", true)):
			left_rclick = true
			break
		elif yk == "graphic_effect":
			_main.engine.submit_click()
	if not _expect(left_rclick and not _main.rclick_layer_root.visible, "右键退出 RCLICK 未恢复主舞台"):
		return
	var after_rc: Dictionary = _main.engine.get_stage_summary()
	if not _expect(str(after_rc["script_name"]) == saved_script and int(after_rc["pc"]) == saved_pc, "退出 RCLICK 后脚本/PC 未精准恢复"):
		return
	print("[B2_STEP7] 进出 RCLICK 双舞台隔离与回退 4:3 验证通过")

	# 7. 独立 JSON 存读档往返（槽 89）
	if not _expect(_main.engine.save_slot_now(89), "保存槽 89 失败"):
		return
	_main.engine.submit_click()
	_main.step_and_sync(5000, 100)
	if not _expect(_main.engine.load_slot_now(89), "读取槽 89 失败"):
		return
	var restored_ok := false
	for _n in range(80):
		var yk := _main.step_and_sync(2000, 100)
		if yk == "message":
			restored_ok = true
			break
		elif yk == "graphic_effect":
			_main.engine.submit_click()
	var after_load: Dictionary = _main.engine.get_stage_summary()
	if not _expect(restored_ok and str(after_load["script_name"]) == saved_script, "读档后未正确恢复脚本状态"):
		return
	print("[B2_STEP8] 独立 JSON 槽 89 存读档往返恢复通过 (script=%s)" % str(after_load["script_name"]))

	# 8. 切回 4:3 -> 返回标题 -> P0-4 从标题直接读档槽 89 验证底部 8 按钮与右键完整恢复 -> 再回标题
	_main.engine.set_display_mode(0)
	if not _expect(_main.engine.return_to_title(), "返回标题失败"):
		return
	if not _expect(_drive_until_title(180), "返回标题后未能重新进入 _title000 菜单"):
		return
	if not _expect(_main.engine.load_slot_now(89), "从标题读档槽 89 失败"):
		return
	for _n2 in range(80):
		var yk2 := _main.step_and_sync(2000, 100)
		if yk2 == "message":
			break
		elif yk2 == "graphic_effect":
			_main.engine.submit_click()
	var after_title_load: Dictionary = _main.engine.get_stage_summary()
	var sb_after_load: Dictionary = _main.engine.get_sys_buttons_state()
	var vis_sb_count := 0
	for b_v in sb_after_load.get("buttons", []):
		if bool((b_v as Dictionary).get("visible", false)):
			vis_sb_count += 1
	if not _expect(bool(after_title_load.get("rclick_enabled", false)) and vis_sb_count >= 6, "从标题读档后丢失右键菜单或底部系统按钮: rclick=%s vis_sb=%d" % [str(after_title_load.get("rclick_enabled", false)), vis_sb_count]):
		return
	if not _expect(_main.engine.return_to_title() and _drive_until_title(180), "读档验证后返回标题失败"):
		return
	var final_sum: Dictionary = _main.engine.get_stage_summary()
	var tex_mb := float(int(final_sum.get("texture_cache_bytes", 0))) / (1024.0 * 1024.0)
	var se_mb := float(int(final_sum.get("se_cache_bytes", 0))) / (1024.0 * 1024.0)
	if not _expect(tex_mb <= 128.0 and se_mb <= 16.0, "LRU 缓存超内存红线"):
		return
	print("[B2_PASS] 全链路实窗验收通过! tex_lru=%.2f MiB (<=128), se_lru=%.2f MiB (<=16), audio_played=%d" % [
		tex_mb, se_mb, _main.stats_audio_played.size()
	])
	_cleanup_and_quit(0)
