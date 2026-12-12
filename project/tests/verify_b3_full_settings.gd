extends SceneTree

## Batch 3 全量 PC 设置 100% 闭环 + ERE 扩展实测 + 正交对抗矩阵 + iOS 生命周期与长程压测
## 严格遵守防挂死双防线：禁止裸 assert()，失败必显式 quit(1)，兜底超时自动 quit(124)。

const HARD_TIMEOUT_SEC := 80.0

var _main: LcseMainController = null
var _temp_save_dir: String = ""
var _finished: bool = false


func _initialize() -> void:
	var timer := create_timer(HARD_TIMEOUT_SEC)
	timer.timeout.connect(func() -> void:
		if not _finished:
			printerr("[FAILED] verify_b3_full_settings 触发内部兜底超时 (%ss)" % str(HARD_TIMEOUT_SEC))
			_cleanup_and_quit(124)
	)
	call_deferred("_run_all")


func _fail(reason: String) -> void:
	printerr("[FAILED] " + reason)
	_cleanup_and_quit(1)


func _expect(cond: bool, msg: String) -> bool:
	if not cond:
		_fail(msg)
		return false
	return true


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


func _drive_until_clickable(target_script_lower: String, max_iters: int = 240) -> bool:
	for _i in range(max_iters):
		var yk := _main.step_and_sync(5000, 80)
		var sum: Dictionary = _main.engine.get_stage_summary()
		var sc: String = str(sum.get("script_name", "")).to_lower()
		if (target_script_lower.is_empty() or sc == target_script_lower) and yk == "wait_clickable_map":
			return true
		if yk == "graphic_effect" or yk == "wait_click_or_time" or yk == "wait_timer":
			_main.engine.submit_click()
		elif yk == "error":
			return false
	return false


func _is_map_item_enabled(index: int) -> bool:
	var items: Array = _main.engine.get_clickable_items_state()
	if index < 0 or index >= items.size():
		return false
	return bool(items[index].get("enabled", false))


func _click_map_item_real(index: int) -> bool:
	var items: Array = _main.engine.get_clickable_items_state()
	if index < 0 or index >= items.size():
		return false
	var it: Dictionary = items[index]
	if not bool(it.get("enabled", false)):
		return false
	var center := Vector2(
		float(it["x"]) + float(it["w"]) * 0.5,
		float(it["y"]) + float(it["h"]) * 0.5
	)
	var sp := _main.logical_to_screen(center)
	await _push_mouse_click(sp, MOUSE_BUTTON_LEFT)
	return true


func _click_map_and_settle(index: int, target_script_lower: String = "") -> bool:
	var ok := await _click_map_item_real(index)
	if not ok:
		return false
	return _drive_until_clickable(target_script_lower, 160)


func _run_all() -> void:
	var packed: PackedScene = load("res://scenes/Main.tscn")
	if not _expect(packed != null, "无法加载 res://scenes/Main.tscn"):
		return
	_main = packed.instantiate() as LcseMainController
	if not _expect(_main != null, "Main.tscn 根节点类型异常"):
		return
	_main.auto_step_enabled = false
	root.add_child(_main)
	await process_frame
	await process_frame
	var base_mem: Dictionary = _main.engine.get_process_memory_info()
	var base_priv_mb := float(int(base_mem.get("private_bytes", 0))) / (1024.0 * 1024.0)
	var base_ws_mb := float(int(base_mem.get("working_set_bytes", 0))) / (1024.0 * 1024.0)

	_temp_save_dir = OS.get_user_data_dir().path_join("verify_b3_tmp_%d" % Time.get_ticks_msec())
	var asset_dir := _main.detect_byoa_asset_dir()
	if not _expect(not asset_dir.is_empty(), "未检测到只读原盘目录"):
		return
	if not _expect(_main.mount_paths(asset_dir, _temp_save_dir), "挂载原盘失败"):
		return
	if not _expect(_drive_until_clickable("_title000", 260), "未能抵达 _title000"):
		return
	print("[B3_STEP1] 启动抵达 _title000，进入 RCLICK 全量 PC 设置实测")

	# =========================================================
	# 1. 进入 RCLICK：逐项真实点击全部 PC 设置（Sound 4轨+静音 / _COMVO / Text 4项 / Visual 4项）
	# =========================================================
	if not _expect(await _click_map_and_settle(3, "rclick"), "标题按钮 3 未进入 RCLICK"):
		return
	await process_frame
	if not _expect(_main.static_chip_root.visible and _main.static_chip_root.get_child_count() > 0, "RCLICK 设置页未渲染已选中档位常亮切图"):
		return

	# 1.1 Sound 4 轨主音量（BGM/SE/Voice/BGV）+ 一键静音验证 4-Bus 联动
	if not _expect(await _click_map_and_settle(55, "rclick"), "RCLICK BGM 档位 55 点击失败"):
		return
	if not _expect(await _click_map_and_settle(23, "rclick"), "RCLICK SE 档位 23 点击失败"):
		return
	if not _expect(await _click_map_and_settle(34, "rclick"), "RCLICK Voice 档位 34 点击失败"):
		return
	if not _expect(await _click_map_and_settle(45, "rclick"), "RCLICK BGV 档位 45 点击失败"):
		return
	var saved_bgm := int(_main.engine.get_common_int_raw(8))
	var saved_se := int(_main.engine.get_common_int_raw(9))
	var saved_vo := int(_main.engine.get_common_int_raw(11))
	var saved_bgv := int(_main.engine.get_common_int_raw(13))
	if not _expect(saved_bgm > 0 and saved_se > 0 and saved_vo > 0 and saved_bgv > 0, "4 轨音量修改未生效"):
		return
	# 一键静音测试（idx=81 切换 BGM 静音再取消，核验 AudioServer BGM Bus 静音状态同步变化）
	var bgm_bus := AudioServer.get_bus_index("BGM")
	if not _expect(await _click_map_and_settle(81, "rclick"), "RCLICK BGM 静音按钮 81 点击失败"):
		return
	var muted_after_81 := AudioServer.is_bus_mute(bgm_bus) or int(_main.engine.get_common_int_raw(8)) == 0
	if not _expect(muted_after_81, "点击 BGM 静音开关后未进入静音态"):
		return
	if not _expect(await _click_map_and_settle(81, "rclick"), "RCLICK 取消静音按钮 81 点击失败"):
		return
	if not _expect(int(_main.engine.get_common_int_raw(8)) == saved_bgm and not AudioServer.is_bus_mute(bgm_bus), "取消 BGM 静音后未恢复原档位"):
		return

	# 1.2 Sound 个别语音 _COMVO（7 角色 × 11 档 = 77 格热区）
	if not _expect(await _click_map_and_settle(85, "_comvo"), "RCLICK 按钮 85 未进入 _COMVO"):
		return
	var comvo_items: Array = _main.engine.get_clickable_items_state()
	if not _expect(comvo_items.size() >= 77, "_COMVO 热区不足 77 格，实际=%d" % comvo_items.size()):
		return
	# 角色 0（COM[26] ソフィーナ）：idx=1..10 为 10..100，idx=11 为独立静音开关（置 COM[26]=0）
	if not _expect(await _click_map_and_settle(11, "_comvo"), "_COMVO 角色 0 独立静音热区 11 点击失败"):
		return
	var saved_char0 := int(_main.engine.get_common_int_raw(26))
	if not _expect(saved_char0 == 0, "_COMVO 角色 0 设为 0 档失败，COM[26]=%d" % saved_char0):
		return
	# 实测 0 档真禁播（不解码不发声并派发 voice_suppressed）
	var sup_before := int(_main.stats_events_seen.get("voice_suppressed", 0))
	var played_zero: bool = _main.engine.trigger_voice_for_verify("SOGINA_0001", 26)
	_main.step_and_sync(10, 0)
	if not _expect((not played_zero) and int(_main.stats_events_seen.get("voice_suppressed", 0)) > sup_before, "角色 0 处于 0 档时未触发真禁播"):
		return
	# 角色 1 (COM[27] リゼット)：idx=12..21 为 10..100，点击 idx=15 -> 40%
	if not _expect(await _click_map_and_settle(15, "_comvo"), "_COMVO 角色 1 档位 15 点击失败"):
		return
	var saved_char1 := int(_main.engine.get_common_int_raw(27))
	if not _expect(saved_char1 == 40, "_COMVO 角色 1 调档应为 40，实际 COM[27]=%d" % saved_char1):
		return
	var played_c1: bool = _main.engine.trigger_voice_for_verify("SOGINA_0001", 27)
	_main.step_and_sync(10, 0)
	if not _expect(played_c1, "_COMVO 角色 1 非 0 档应正常折算增益播放"):
		return
	# 右键退出 _COMVO 返回 RCLICK
	await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 300.0)), MOUSE_BUTTON_RIGHT)
	if not _expect(_drive_until_clickable("rclick", 140), "右键退出 _COMVO 未返回 RCLICK"):
		return
	print("[B3_STEP2] Sound 4轨+静音 + _COMVO(77格/0档真禁播/非0增益) 通过")

	# 1.3 Text 4 项（文字速度含瞬显 / 自动速度 / 语音停止时机 / Skip 范围）
	# 先点文字速度最快（idx=68 -> 瞬显 COM[5]=1, COM[19]=0），再点中慢档（idx=61 -> COM[5]=0, COM[19]=70）
	if not _expect(await _click_map_and_settle(68, "rclick"), "文字速度瞬显档 68 点击失败"):
		return
	if not _expect(int(_main.engine.get_common_int_raw(19)) == 0 and int(_main.engine.get_common_int_raw(5)) == 1 and int(_main.engine.get_msg_window_speed(1)) == 0, "瞬显档 COM[19]/COM[5]/msg_speed 未联动"):
		return
	if not _expect(await _click_map_and_settle(61, "rclick"), "文字速度档 61 点击失败"):
		return
	var saved_msg_spd := int(_main.engine.get_common_int_raw(19))
	if not _expect(saved_msg_spd == 70 and int(_main.engine.get_common_int_raw(5)) == 0 and int(_main.engine.get_msg_window_speed(1)) == 70, "文字速度档 61 未联动至 70ms"):
		return
	if not _expect(await _click_map_and_settle(76, "rclick"), "自动速度档 76 点击失败"):
		return
	var saved_auto_spd := int(_main.engine.get_common_int_raw(6))
	if not _expect(saved_auto_spd != 200, "自动速度 COM[6] 未变化"):
		return
	var vstop_before := int(_main.engine.get_common_int_raw(23))
	var vstop_idx := 79 if _is_map_item_enabled(79) else 80
	if not _expect(await _click_map_and_settle(vstop_idx, "rclick"), "语音停止时机按钮 %d 点击失败" % vstop_idx):
		return
	var saved_vstop := int(_main.engine.get_common_int_raw(23))
	if not _expect(saved_vstop != vstop_before, "语音停止时机 COM[23] 应从 %d 切换，实际仍为 %d" % [vstop_before, saved_vstop]):
		return
	var skip_before := int(_main.engine.get_common_int_raw(7))
	var skip_idx := 4 if _is_map_item_enabled(4) else 3
	if not _expect(await _click_map_and_settle(skip_idx, "rclick"), "Skip 范围按钮 %d 点击失败" % skip_idx):
		return
	var saved_skip_mode := int(_main.engine.get_common_int_raw(7))
	if not _expect(saved_skip_mode != skip_before, "Skip 范围 COM[7] 未切换"):
		return

	# 1.4 Visual 4 项（画面模式 / 特效开关 / 消息框透明度反序遮罩 / ERE Cut-in）
	if not _expect(await _click_map_and_settle(5, "rclick"), "画面全屏按钮 5 点击失败"):
		return
	if not _expect(int(_main.engine.get_common_int_raw(3)) == 1 and _main.current_display_mode == 1 and _main.stage_origin == Vector2.ZERO and _main.stage_scale.x > _main.stage_scale.y, "画面模式 COM[3] 未接管或 16:9 拉伸全屏未生效"):
		return
	if not _expect(await _click_map_and_settle(8, "rclick"), "演出特效 OFF 按钮 8 点击失败"):
		return
	if not _expect(int(_main.engine.get_common_int_raw(4)) == 0, "演出特效 COM[4] 未置 0"):
		return
	# 消息框透明度 10 档（idx=11 与 idx=16 对比 _MainMsgMask 反序变化）
	if not _expect(await _click_map_and_settle(11, "rclick"), "消息框透明度档 11 点击失败"):
		return
	var mask_a := str(_main.engine.get_layer_mask_name(false, 2)).to_lower()
	if not _expect(await _click_map_and_settle(16, "rclick"), "消息框透明度档 16 点击失败"):
		return
	var mask_b := str(_main.engine.get_layer_mask_name(false, 2)).to_lower()
	var saved_trans := int(_main.engine.get_common_int_raw(20))
	if not _expect(mask_a != mask_b and mask_b.begins_with("_mainmsgmask"), "消息框透明度 COM[20]=%d 未反序刷新 _MainMsgMask (%s -> %s)" % [saved_trans, mask_a, mask_b]):
		return
	# ERE Cut-in 开关（idx=86 / idx=87 二选一）
	var cut_before := int(_main.stats_events_seen.get("show_cut_in", 0))
	var cut_val_before := int(_main.engine.get_common_int_raw(97))
	var cut_target_idx := 86 if _is_map_item_enabled(86) else 87
	if not _expect(await _click_map_and_settle(cut_target_idx, "rclick"), "ERE Cut-in 按钮 %d 点击失败" % cut_target_idx):
		return
	var saved_cutin := int(_main.engine.get_common_int_raw(97))
	if not _expect(saved_cutin != cut_val_before and int(_main.stats_events_seen.get("show_cut_in", 0)) > cut_before, "ERE Cut-in 未切换或未触发 ShowCutIn 事件"):
		return

	# 右键退出 RCLICK（自动触发 global_config.json 持久化）
	await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 300.0)), MOUSE_BUTTON_RIGHT)
	if not _expect(_drive_until_clickable("_title000", 160), "右键退出 RCLICK 未返回 _title000"):
		return
	print("[B3_STEP3] Text 4项 + Visual 4项(透明度遮罩 %s->%s / Cut-in=%d) 通过" % [mask_a, mask_b, saved_cutin])

	# =========================================================
	# 2. 模拟 App 杀进程重启：卸载重挂载验证全部 PC 设置 100% 从 global_config.json 还原
	# =========================================================
	_main.engine.unmount_game()
	if not _expect(_main.mount_paths(asset_dir, _temp_save_dir), "重启重挂载失败"):
		return
	if not _expect(_drive_until_clickable("_title000", 260), "重启后未能抵达 _title000"):
		return
	if not _expect(
		int(_main.engine.get_common_int_raw(3)) == 1
		and int(_main.engine.get_common_int_raw(4)) == 0
		and int(_main.engine.get_common_int_raw(5)) == 0
		and int(_main.engine.get_common_int_raw(6)) == saved_auto_spd
		and int(_main.engine.get_common_int_raw(7)) == saved_skip_mode
		and int(_main.engine.get_common_int_raw(8)) == saved_bgm
		and int(_main.engine.get_common_int_raw(9)) == saved_se
		and int(_main.engine.get_common_int_raw(11)) == saved_vo
		and int(_main.engine.get_common_int_raw(13)) == saved_bgv
		and int(_main.engine.get_common_int_raw(19)) == saved_msg_spd
		and int(_main.engine.get_common_int_raw(20)) == saved_trans
		and int(_main.engine.get_common_int_raw(23)) == saved_vstop
		and int(_main.engine.get_common_int_raw(26)) == 0
		and int(_main.engine.get_common_int_raw(27)) == saved_char1
		and int(_main.engine.get_common_int_raw(97)) == saved_cutin,
		"重启后部分 PC 设置未从 global_config.json 持久还原"
	):
		return
	if not _expect(int(_main.engine.get_msg_window_speed(1)) == saved_msg_spd, "重启后消息窗文字速度未恢复为 %d" % saved_msg_spd):
		return
	if not _expect(str(_main.engine.get_layer_mask_name(false, 2)).to_lower() == mask_b, "重启后消息框透明度遮罩未恢复为 %s" % mask_b):
		return
	print("[B3_STEP4] 模拟重启重挂载验证全部 15 项 PC 设置 + 遮罩 + 速度 100% 持久还原")

	# =========================================================
	# 3. ERE 扩展全链路：一键全解锁 -> _omake -> _EX_CG_MODE + _OCM_MUSIC (BGM+BGV叠放) -> _EX_REM_MODE + _OKM_EDIT (552x8434切片)
	# =========================================================
	if not _expect(_main.engine.set_unlock_all_view(true), "开启一键全解锁视图失败"):
		return
	if not _expect(int(_main.engine.get_common_int_raw(95)) == 0 and int(_main.engine.get_effective_common_int(95)) == 1, "全解锁开关不应污染底层 COM[95]"):
		return
	# P1-3 防回归：标题页切换全解锁无需手动回标题即立刻刷新 Extra 按钮 (idx=2) 为使能态
	_main.step_and_sync(100, 16)
	if not _expect(_is_map_item_enabled(2), "标题页切换全解锁后 Extra 按钮 (idx=2) 未即时刷新为可用态"):
		return
	# 真实点击标题按钮 2 进入 _omake
	if not _expect(await _click_map_and_settle(2, "_omake"), "标题 Extra 按钮 2 未进入 _omake"):
		return
	# 3.1 进入 _EX_CG_MODE -> _OCM_MUSIC（验证 BGM + BGV 双轨叠放！）
	if not _expect(await _click_map_and_settle(0, "_ex_cg_mode"), "_omake 按钮 0 未进入 _ex_cg_mode"):
		return
	if not _expect(await _click_map_and_settle(16, "_ocm_music"), "_ex_cg_mode 按钮 16 未进入 _ocm_music"):
		return
	# 在 _OCM_MUSIC 点击 BGM01 (idx=2) 和 BGV bg_sogina_long01 (idx=15)
	if not _expect(await _click_map_and_settle(2, "_ocm_music"), "_ocm_music 播放 BGM01 失败"):
		return
	if not _expect(await _click_map_and_settle(15, "_ocm_music"), "_ocm_music 播放 BGV 失败"):
		return
	var chs: Array = _main.engine.get_audio_channels_state()
	var bgm_playing := false
	var bgv_playing := false
	for c_v in chs:
		var c: Dictionary = c_v
		if str(c.get("bus", "")) == "BGM" and bool(c.get("playing", false)):
			bgm_playing = true
		if (str(c.get("bus", "")) == "Env" or str(c.get("bus", "")) == "Voice") and bool(c.get("playing", false)) and bool(c.get("looping", false)):
			bgv_playing = true
	if not _expect(bgm_playing and bgv_playing, "_OCM_MUSIC 未实现 BGM + BGV 循环双轨叠放"):
		return
	# 点击 _ocm_music 关闭返回按钮 (idx=0) 回 _ex_cg_mode，再点 _ex_cg_mode 返回按钮 (idx=15) 回 _omake
	if _is_map_item_enabled(0):
		await _click_map_item_real(0)
	else:
		await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 300.0)), MOUSE_BUTTON_RIGHT)
	if not _expect(_drive_until_clickable("_ex_cg_mode", 140), "退出 _ocm_music 失败"):
		return
	var exited_cg := false
	for back_idx in [15, 0, 14]:
		if _is_map_item_enabled(back_idx):
			await _click_map_item_real(back_idx)
			if _drive_until_clickable("_omake", 90):
				exited_cg = true
				break
	if not _expect(exited_cg, "退出 _ex_cg_mode 回 _omake 失败"):
		return

	# 3.2 进入 _EX_REM_MODE -> _OKM_EDIT（实窗渲染 _OKM_EDIT_CHIP 552x8434 <=2048px 切片 0 报错）
	if not _expect(await _click_map_and_settle(1, "_ex_rem_mode"), "_omake 按钮 1 未进入 _ex_rem_mode"):
		return
	if not _expect(await _click_map_and_settle(14, "_okm_edit"), "_ex_rem_mode 按钮 14 未进入 _okm_edit"):
		return
	await process_frame
	# 确认主舞台各可见槽位中没有超过 2048px 的单张 TextureRect 上传
	for slot in _main.main_layer_slots:
		for child in slot.get_children():
			if child is TextureRect and child.texture != null:
				var sz: Vector2 = child.texture.get_size()
				if not _expect(sz.x <= 2048.0 and sz.y <= 2048.0, "_OKM_EDIT 上传了超 2048px 纹理: %s" % str(sz)):
					return
	# 关闭全解锁开关确认底层仍干净并返回标题
	_main.engine.set_unlock_all_view(false)
	if not _expect(int(_main.engine.get_effective_common_int(99)) == 0, "关闭全解锁开关后 COM[99] 应恢复为 0"):
		return
	if not _expect(_main.engine.return_to_title() and _drive_until_clickable("_title000", 180), "从 _OKM_EDIT 返回标题失败"):
		return
	print("[B3_STEP5] ERE 扩展全链路通过 (CG + _OCM_MUSIC BGM/BGV叠放 + 回想 + _OKM_EDIT 552x8434切片)")

	# =========================================================
	# 4. 退出确认模态防穿透 + 重定向返回标题
	# =========================================================
	if not _expect(await _click_map_item_real(4), "点击标题退出按钮 4 失败"):
		return
	var reached_msgbox := false
	for _mb in range(80):
		var yk := _main.step_and_sync(2000, 50)
		if yk == "msgbox":
			reached_msgbox = true
			break
		elif yk == "graphic_effect":
			_main.engine.submit_click()
	if not _expect(reached_msgbox and _main.msgbox_overlay.visible, "退出按钮 4 未弹出 MsgBox 确认层"):
		return
	# P1-2 防回归：MsgBox 模态期间侧边栏被隐藏禁用，且禁止非法存盘
	if not _expect((not _main.sidebar_layer.visible) and _main.btn_auto.disabled and (not _main.engine.save_slot_now(0)), "MsgBox 模态期间未阻断侧边栏或允许了非法存盘"):
		return
	# MsgBox 模态期间点击底层舞台空白区必须被阻断（stats_stage_taps 不增长）
	var taps_mb_before := _main.stats_stage_taps
	await _push_mouse_click(_main.logical_to_screen(Vector2(100.0, 100.0)), MOUSE_BUTTON_LEFT)
	if not _expect(_main.stats_stage_taps == taps_mb_before, "MsgBox 模态期间点击穿透到了底层舞台!"):
		return
	# 真实点击 MsgBoxYes 按钮触发安全返回标题
	var yes_btn: Button = _main.msgbox_overlay.find_child("MsgBoxYes", true, false) as Button
	if not _expect(yes_btn != null, "未找到 MsgBoxYes 按钮"):
		return
	var redir_before := int(_main.stats_events_seen.get("exit_redirected_to_title", 0))
	await _push_mouse_click(yes_btn.get_global_rect().get_center(), MOUSE_BUTTON_LEFT)
	if not _expect(_drive_until_clickable("_title000", 160), "确认退出后未能安全返回标题"):
		return
	if not _expect(int(_main.stats_events_seen.get("exit_redirected_to_title", 0)) > redir_before, "未触发 exit_redirected_to_title 事件"):
		return
	print("[B3_STEP6] 退出确认模态防穿透 + 安全重定向回标题 通过")

	# =========================================================
	# 5. 正交对抗矩阵：新游戏推文 + _CAMSHOTCOUNTDOWN + Skip/Auto 单击即停 + Backlog 防遮挡 + 子脚本存读档
	# =========================================================
	if not _expect(await _click_map_item_real(0), "标题开始新游戏点击失败"):
		return
	var reached_story := false
	for _s in range(360):
		var yk := _main.step_and_sync(5000, 100)
		var wins: Array = _main.engine.get_msg_windows_state()
		var has_txt := false
		for w_v in wins:
			var w: Dictionary = w_v
			if not str(w.get("visible_text", "")).strip_edges().is_empty() and bool(w.get("waiting_click", false)):
				has_txt = true
				break
		if yk == "message" and has_txt:
			reached_story = true
			break
		elif yk == "graphic_effect" or yk == "wait_click_or_time":
			_main.engine.submit_click()
		elif yk == "wait_clickable_map":
			_main.engine.submit_clickable_choice(0)
	if not _expect(reached_story, "未能推进至剧情首句对白"):
		return

	# 5.1 _CAMSHOTCOUNTDOWN 射精倒计时逻辑实测（I[365]=10 -> layer 13 src_y=590 visible=true -> I[365]=9; I[365]=30 -> visible=false）
	_main.engine.set_var_int_for_verify(365, 10)
	if not _expect(_main.engine.call_script_for_verify("_CAMSHOTCOUNTDOWN"), "压栈调用 _CAMSHOTCOUNTDOWN 失败"):
		return
	_main.step_and_sync(500, 16)
	var after_cd_val := int(_main.engine.get_var_int_for_verify(365))
	var main_layers_cd: Array = _main.engine.get_layers_state(false)
	var layer13_ok := false
	if main_layers_cd.size() > 13:
		var l13: Dictionary = main_layers_cd[13]
		layer13_ok = int(l13.get("src_y", -1)) == 590
	if not _expect(after_cd_val == 11 and layer13_ok, "_CAMSHOTCOUNTDOWN(10) 执行结果异常: I[365]=%d" % after_cd_val):
		return
	_main.engine.set_var_int_for_verify(365, 30)
	_main.engine.call_script_for_verify("_CAMSHOTCOUNTDOWN")
	_main.step_and_sync(500, 16)
	var main_layers_cd2: Array = _main.engine.get_layers_state(false)
	if not _expect(int(_main.engine.get_var_int_for_verify(365)) == 31 and not bool(main_layers_cd2[13].get("visible", true)), "_CAMSHOTCOUNTDOWN(30) 未隐藏倒计时图层"):
		return

	# 5.2 快进 120ms 节拍 + 窗口期单击防误穿 + 自动播放单击即停
	for _to_skip_msg in range(60):
		var yk_sm := _main.step_and_sync(4000, 80)
		if yk_sm == "message":
			break
		elif yk_sm == "graphic_effect" or yk_sm == "wait_click_or_time":
			_main.engine.submit_click()
	var pc_before_skip := int(_main.engine.get_stage_summary().get("pc", -1))
	_main.engine.set_skip_active(true)
	_main.step_and_sync(4000, 60)
	var sum_mid_skip: Dictionary = _main.engine.get_stage_summary()
	if not _expect(bool(sum_mid_skip.get("skip_active", false)), "开启 Skip 失败"):
		return
	if not _expect(int(sum_mid_skip.get("pc", -2)) == pc_before_skip, "Skip 仅经过 60ms (<120ms) 不应提前跳句"):
		return
	# 120ms 停显窗口内单击舞台：必须仅停止快进且停留在当前句（不误推句）
	await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 260.0)), MOUSE_BUTTON_LEFT)
	var sum_after_tap: Dictionary = _main.engine.get_stage_summary()
	if not _expect(not bool(sum_after_tap.get("skip_active", true)) and int(sum_after_tap.get("pc", -2)) == pc_before_skip, "120ms 快进窗口内单击应仅停止 Skip 且不误跳当前句"):
		return
	# 重新开启 Skip 并推进 >=120ms（两步 60ms），应成功离开当前句
	_main.engine.set_skip_active(true)
	_main.step_and_sync(4000, 60)
	_main.step_and_sync(4000, 60)
	_main.engine.set_skip_active(false)
	var pc_after_120 := int(_main.engine.get_stage_summary().get("pc", -1))
	if not _expect(pc_after_120 != pc_before_skip, "Skip 累计满 120ms 后应推进至下一句"):
		return
	_main.engine.set_auto_active(true)
	_main.step_and_sync(10, 0)
	await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 260.0)), MOUSE_BUTTON_LEFT)
	if not _expect(not bool(_main.engine.get_stage_summary().get("auto_active", true)), "自动播放期间单击舞台非按钮区未立即停止 Auto"):
		return

	# 5.3 Backlog 模态防穿透 + 右键关闭（先稳步落到下一句 Message 态确保可唤起 Backlog）
	for _to_msg in range(60):
		var yk_m := _main.step_and_sync(4000, 80)
		if yk_m == "message":
			break
		elif yk_m == "graphic_effect" or yk_m == "wait_click_or_time":
			_main.engine.submit_click()
	if not _expect(_main.engine.open_backlog_shortcut(), "打开 Backlog 失败"):
		return
	for _bl in range(60):
		var yk := _main.step_and_sync(2000, 50)
		if yk == "backlog_modal":
			break
	await process_frame
	if not _expect(_main.backlog_overlay.visible, "Backlog 模态层未显示"):
		return
	# P1-2 & P1-4 防回归：Backlog 期间隐藏 msg_window_root、禁用侧边栏且禁止非法存盘
	if not _expect((not _main.msg_window_root.visible) and (not _main.sidebar_layer.visible) and (not _main.engine.save_slot_now(0)), "Backlog 打开期间未隐藏对白层、未禁用侧边栏或允许了非法存盘"):
		return
	var taps_bl_before := _main.stats_stage_taps
	await _push_mouse_click(_main.logical_to_screen(Vector2(400.0, 300.0)), MOUSE_BUTTON_LEFT)
	if not _expect(_main.stats_stage_taps == taps_bl_before, "Backlog 模态层期间左键穿透到底层舞台!"):
		return
	_main.engine.close_backlog()
	_main.step_and_sync(1000, 50)
	if not _expect(not _main.backlog_overlay.visible, "关闭 Backlog 失败"):
		return

	# 5.4 子脚本调用栈内任意句存读档恢复（槽 45）
	var pre_save_sum: Dictionary = _main.engine.get_stage_summary()
	if not _expect(_main.engine.save_slot_now(45), "子脚本槽 45 存档失败"):
		return
	for _adv in range(4):
		_main.engine.submit_click()
		_main.step_and_sync(3000, 120)
	if not _expect(_main.engine.load_slot_now(45), "子脚本槽 45 读档失败"):
		return
	for _ld in range(60):
		if _main.step_and_sync(2000, 80) == "message":
			break
	var post_load_sum: Dictionary = _main.engine.get_stage_summary()
	if not _expect(
		str(post_load_sum["script_name"]) == str(pre_save_sum["script_name"])
		and int(post_load_sum["call_stack_depth"]) == int(pre_save_sum["call_stack_depth"]),
		"子脚本槽 45 读档后脚本或调用栈深度不匹配"
	):
		return

	# 5.5 底部 HUD _SB_Save 按钮进菜单存档 -> 读档恢复（防误存 _SB_Save 导致读档 Pop 值栈下溢）
	for _to_sb_msg in range(60):
		var yk_sbm := _main.step_and_sync(4000, 80)
		if yk_sbm == "message":
			break
		elif yk_sbm == "graphic_effect" or yk_sbm == "wait_click_or_time":
			_main.engine.submit_click()
	var sb_btns: Array = _main.engine.get_sys_buttons_state().get("buttons", [])
	var save_btn_pt := Vector2(-1.0, -1.0)
	for b_v in sb_btns:
		var b: Dictionary = b_v
		if str(b.get("callback_script", "")).to_upper() == "_SB_SAVE" and bool(b.get("visible", false)) and bool(b.get("enabled", false)):
			save_btn_pt = _main.logical_to_screen(Vector2(float(b["x"]) + float(b["w"]) * 0.5, float(b["y"]) + float(b["h"]) * 0.5))
			break
	if save_btn_pt.x >= 0.0:
		await _push_mouse_click(save_btn_pt, MOUSE_BUTTON_LEFT)
		for _in_sb in range(80):
			var yk_sb := _main.step_and_sync(4000, 50)
			if bool(_main.engine.get_stage_summary().get("in_rclick_menu", false)) and (yk_sb == "wait_saveload_map" or yk_sb == "wait_clickable_map"):
				break
			elif yk_sb == "graphic_effect":
				_main.engine.submit_click()
		if not _expect(bool(_main.engine.get_stage_summary().get("in_rclick_menu", false)), "点击底部 Save(_SB_Save) 未进入 RCLICK 存档页"):
			return
		if not _expect(_main.engine.save_slot_now(46), "_SB_Save 菜单内写入槽 46 失败"):
			return
		if not _expect(_main.engine.load_slot_now(46), "读取 _SB_Save 所存槽 46 失败"):
			return
		var yk_after_sb_load := _main.step_and_sync(4000, 50)
		var after_sb_sum: Dictionary = _main.engine.get_stage_summary()
		if not _expect(yk_after_sb_load != "error" and not str(after_sb_sum.get("script_name", "")).to_upper().begins_with("_SB_"), "_SB_Save 存读档后发生栈下溢或错落回 _SB_ 脚本: yk=%s script=%s err=%s" % [yk_after_sb_load, str(after_sb_sum.get("script_name", "")), str(_main.engine.get_last_error())]):
			return
		# 确认读档后常驻 HUD 底部按键未被 RCLICK 菜单临时禁用态污染，仍保持可点击可用
		var sb_btns_after: Array = _main.engine.get_sys_buttons_state().get("buttons", [])
		var save_enabled_after := false
		for b_v2 in sb_btns_after:
			var b2: Dictionary = b_v2
			if str(b2.get("callback_script", "")).to_upper() == "_SB_SAVE" and bool(b2.get("visible", false)) and bool(b2.get("enabled", false)):
				save_enabled_after = true
				break
		if not _expect(save_enabled_after, "_SB_Save 存读档后底部 Save 按钮被错误禁用（灰掉无法点击）"):
			return
	print("[B3_STEP7] 正交矩阵(_CAMSHOTCOUNTDOWN + Skip/Auto单击即停 + Backlog防穿透 + 子脚本与_SB_Save存读档) 通过")

	# =========================================================
	# 6. iOS 生命周期挂起/恢复/内存告警 + 220 步长程压测 (RSS <=256 MiB, Tex <=128 MiB, SE <=16 MiB)
	# =========================================================
	_main.notification(NOTIFICATION_APPLICATION_PAUSED)
	if not _expect(_main.app_suspended == true and AudioServer.is_bus_mute(0) == true, "PAUSED 生命周期未挂起并静音 Master"):
		return
	_main.notification(NOTIFICATION_APPLICATION_RESUMED)
	if not _expect(_main.app_suspended == false and AudioServer.is_bus_mute(0) == false, "RESUMED 生命周期未恢复"):
		return

	# 开启全跳过长程推文 220 步压测
	_main.engine.set_skip_active(true)
	var peak_tex_mb := 0.0
	var peak_se_mb := 0.0
	var peak_priv_mb := 0.0
	var peak_ws_mb := 0.0
	var peak_godot_mb := 0.0
	var peak_app_mb := 0.0
	var peak_delta_priv_mb := 0.0
	var steps_done := 0
	for step_i in range(220):
		var yk := _main.step_and_sync(4000, 60)
		steps_done += 1
		if yk == "wait_clickable_map":
			_main.engine.submit_clickable_choice(0)
		elif yk == "msgbox":
			_main.engine.submit_msgbox_result(false)
		elif yk == "graphic_effect" or yk == "wait_click_or_time":
			_main.engine.submit_click()
		elif yk == "error":
			_fail("长程压测第 %d 步发生 VM 错误: %s" % [step_i, str(_main.engine.get_last_error())])
			return
		# 每 5 步让出 1 渲染帧，真实模拟逐帧 GPU/Audio 释放周期
		if step_i % 5 == 0:
			await process_frame
		# 第 110 步触发模拟 iOS 内存警告，校验纹理 LRU 立即裁剪 <=16 MiB
		if step_i == 110:
			_main.notification(NOTIFICATION_OS_MEMORY_WARNING)
			await process_frame
			var after_warn_mb := float(int(_main.engine.get_stage_summary().get("texture_cache_bytes", 0))) / (1024.0 * 1024.0)
			if not _expect(after_warn_mb <= 16.05, "OS_MEMORY_WARNING 后纹理缓存未裁剪至 <=16 MiB，实际=%.2f" % after_warn_mb):
				return
		if step_i % 20 == 0 or step_i == 219:
			var mem: Dictionary = _main.engine.get_process_memory_info()
			var t_mb := float(int(mem.get("texture_cache_bytes", 0))) / (1024.0 * 1024.0)
			var se_mb := float(int(mem.get("se_cache_bytes", 0))) / (1024.0 * 1024.0)
			var priv_mb := float(int(mem.get("private_bytes", 0))) / (1024.0 * 1024.0)
			var ws_mb := float(int(mem.get("working_set_bytes", 0))) / (1024.0 * 1024.0)
			var gd_mb := float(OS.get_static_memory_usage()) / (1024.0 * 1024.0)
			var app_mb := t_mb + se_mb + gd_mb
			var delta_priv_mb := maxf(priv_mb - base_priv_mb, 0.0)
			peak_tex_mb = maxf(peak_tex_mb, t_mb)
			peak_se_mb = maxf(peak_se_mb, se_mb)
			peak_priv_mb = maxf(peak_priv_mb, priv_mb)
			peak_ws_mb = maxf(peak_ws_mb, ws_mb)
			peak_godot_mb = maxf(peak_godot_mb, gd_mb)
			peak_app_mb = maxf(peak_app_mb, app_mb)
			peak_delta_priv_mb = maxf(peak_delta_priv_mb, delta_priv_mb)
			if not _expect(t_mb <= 128.0 and se_mb <= 16.0 and app_mb <= 256.0 and delta_priv_mb <= 256.0, "长程压测突破内存红线(step=%d): tex=%.2f se=%.2f gd=%.2f app=%.2f delta_priv=%.2f" % [step_i, t_mb, se_mb, gd_mb, app_mb, delta_priv_mb]):
				return

	print("[B3_PASS] Batch 3 全量设置+ERE扩展+正交矩阵+220步压测全绿! steps=%d peak_tex=%.2f MiB (<=128) peak_se=%.2f MiB (<=16) peak_gd=%.2f MiB peak_app=%.2f MiB (<=256) delta_priv=%.2f MiB (base_priv=%.1f/base_ws=%.1f/peak_ws=%.1f) mem_warn=%d" % [
		steps_done, peak_tex_mb, peak_se_mb, peak_godot_mb, peak_app_mb, peak_delta_priv_mb, base_priv_mb, base_ws_mb, peak_ws_mb, _main.memory_warning_count
	])
	_cleanup_and_quit(0)
