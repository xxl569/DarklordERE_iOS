//! ダークロード ERE 只读原盘秒级冒烟验收与核心不变量测试。
//!
//! 严格只读访问 `U:\anti\yz\raw_games\ダークロード ERE`，绝不向原盘写入任何字节。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcse_core::{
    audit_all_snx, compose_rgb_with_mask, decode_png_rgba, decode_wav_to_pcm16,
    effective_voice_gain_db, is_valid_ogg, slice_image_safe, DisplayMode, EntryType, GameVfs,
    JsonSaveStore, LcseVm, Necemem, SeAudioCache, TextDecoder, TextureCache, VmEvent, VmYield,
    MAX_TEXTURE_TILE_DIM,
};

const RAW_GAME_DIR: &str = r"U:\anti\yz\raw_games\ダークロード ERE";

fn open_raw_vfs() -> Option<Arc<GameVfs>> {
    let p = Path::new(RAW_GAME_DIR);
    if !p.exists() {
        return None;
    }
    Some(Arc::new(GameVfs::open(p).expect("打开原盘只读 VFS 失败")))
}

fn make_temp_save_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "darklord_ere_ios_test_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn smoke_dual_archives_case_insensitive_and_bgm() {
    let Some(vfs) = open_raw_vfs() else {
        eprintln!("原盘目录不存在，跳过原盘冒烟测试");
        return;
    };

    // 精确条目数核验
    assert_eq!(vfs.body_pack().len(), 3_791, "lcsebody1 应精确为 3,791 条");
    assert_eq!(
        vfs.sound_pack().len(),
        10_613,
        "soundPackSEVo 应精确为 10,613 条"
    );

    // 大小写无关索引核验（适配 iOS APFS）
    assert!(vfs.get_snx_encrypted("init").is_ok());
    assert!(vfs.get_snx_encrypted("INIT").is_ok());
    assert!(vfs.get_png_bytes("_okm_edit_chip").is_ok());
    assert!(vfs.get_png_bytes("_OKM_EDIT_CHIP").is_ok());
    assert!(vfs.get_sound_bytes("se044c").is_ok());
    assert!(vfs.get_sound_bytes("SE044C").is_ok());

    // 12 轨根目录 BGM 全量核验
    for i in 1..=12 {
        let name = format!("bgm{i:02}");
        let path = vfs
            .find_external_bgm(&name)
            .unwrap_or_else(|| panic!("缺少根目录 BGM: {name}"));
        let head = std::fs::read(path).expect("读取 BGM 失败");
        assert!(is_valid_ogg(&head), "{name} 不是合法 OGG 文件");
    }

    // uif_config.json 975 对映射表核验
    let uif_path = vfs
        .find_root_file("uif_config.json")
        .expect("缺少 uif_config.json");
    let file_dec = TextDecoder::from_uif_config_file(uif_path).expect("解析 uif_config.json 失败");
    let builtin_dec = TextDecoder::new_builtin();
    assert_eq!(file_dec.substitution_count(), 975);
    assert_eq!(builtin_dec.substitution_count(), 975);
    assert_eq!(
        file_dec.apply_substitution("確認啓動領戯龜標題"),
        builtin_dec.apply_substitution("確認啓動領戯龜標題")
    );
}

#[test]
fn smoke_all_269_snx_zero_unknown_opcode_and_syscall() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    // NECEMEM 8 池尺寸校验
    let nece = Necemem::parse_encrypted(vfs.get_snx_encrypted("NECEMEM").unwrap())
        .expect("解析 NECEMEM 失败");
    assert_eq!(nece.n_int, 389);
    assert_eq!(nece.n_bool, 46);
    assert_eq!(nece.n_str, 27);
    assert_eq!(nece.n_const_int, 779);
    assert_eq!(nece.n_const_bool, 0);
    assert_eq!(nece.n_const_str, 6);
    assert_eq!(nece.n_common_int, 798);
    assert_eq!(nece.n_common_bool, 30_801);

    // 全量 269 条 SNX 静态审计：0 未知 Opcode、0 未知 Syscall
    let report = audit_all_snx(&vfs).expect("全量 SNX 静态审计失败");
    assert_eq!(report.script_count, 269, "标准 SNX 应精确为 269 条");
    assert_eq!(report.used_opcodes.len(), 20, "本作实证使用 20 个 Opcode");
    assert_eq!(report.used_syscalls.len(), 106, "本作实证使用 106 个 Syscall");
}

#[test]
fn smoke_float_wav_tag3_and_se_lru_cache() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    let (raw_wav, ty) = vfs.get_sound_bytes("SE044C").expect("缺少 SE044C");
    assert_eq!(ty, EntryType::Wav);
    let pcm = decode_wav_to_pcm16(raw_wav).expect("IEEE Float WAV SE044C 解码失败");
    assert_eq!(pcm.source_format_tag, 3, "SE044C 应为 IEEE Float (tag=3)");
    assert_eq!(pcm.channels, 2);
    assert_eq!(pcm.sample_rate, 22_050);
    assert!(!pcm.samples.is_empty());
    assert!(
        pcm.samples.iter().any(|&s| s.abs() > 100),
        "转换后的 PCM16 不应全静音"
    );

    // 验证 SE LRU 缓存严格遵守字节上限
    let mut se_cache = SeAudioCache::new(512 * 1024);
    let loaded = se_cache
        .get_or_load_wav(&vfs, "se044c")
        .expect("通过 SeAudioCache 加载 SE044C 失败");
    assert_eq!(loaded.samples.len(), pcm.samples.len());
    assert!(se_cache.current_bytes() <= se_cache.max_bytes());
}

#[test]
fn smoke_rgb_mask_compose_oversized_552x8434_slice_and_texture_lru() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    // 1. RGB + 独立灰度 Mask 预合成实测（_MainMsg + _MainMsgMask5）
    let main_msg = decode_png_rgba(vfs.get_png_bytes("_MainMsg").unwrap()).unwrap();
    let main_mask = decode_png_rgba(vfs.get_png_bytes("_MainMsgMask5").unwrap()).unwrap();
    let composed = compose_rgb_with_mask(&main_msg, &main_mask);
    assert_eq!(composed.width, main_msg.width);
    assert_eq!(composed.height, main_msg.height);
    // 校验预合成后确实包含不同 Alpha 值（透明与非透明并存）
    let has_transparent = composed.pixels.as_chunks::<4>().0.iter().any(|p| p[3] == 0);
    let has_visible = composed.pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 0);
    assert!(
        has_transparent && has_visible,
        "_MainMsg + _MainMsgMask5 预合成应产生有效 Alpha 蒙版"
    );

    // 2. 超大纹理 _OKM_EDIT_CHIP (552×8434) 安全切片 <= 2048px
    let chip = decode_png_rgba(vfs.get_png_bytes("_OKM_EDIT_CHIP").unwrap()).unwrap();
    assert_eq!(chip.width, 552);
    assert_eq!(chip.height, 8434);
    let tiles = slice_image_safe(&chip, MAX_TEXTURE_TILE_DIM);
    assert_eq!(tiles.len(), 5);
    let total_h: u32 = tiles.iter().map(|t| t.image.height).sum();
    assert_eq!(total_h, 8434);
    for t in &tiles {
        assert!(t.image.width <= MAX_TEXTURE_TILE_DIM);
        assert!(t.image.height <= MAX_TEXTURE_TILE_DIM);
    }

    // 3. 纹理 LRU 缓存硬字节限制验证（刻意设置 8 MiB 小预算测驱逐）
    let mut tex_cache = TextureCache::new(8 * 1024 * 1024);
    let _ = tex_cache
        .get_or_load(&vfs, "_MainMsg", Some("_MainMsgMask5"))
        .unwrap();
    let _ = tex_cache.get_or_load(&vfs, "_SysBtn", Some("_SysBtnMask")).unwrap();
    let _ = tex_cache.get_or_load(&vfs, "_Sys_BG", None).unwrap();
    let _ = tex_cache.get_or_load(&vfs, "_voice_bg", None).unwrap();
    assert!(
        tex_cache.current_bytes() <= tex_cache.max_bytes(),
        "纹理 LRU 绝不可突破字节预算"
    );
}

#[test]
fn smoke_vm_init_title_rclick_story_save_load_and_unlock_view() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    let save_dir = make_temp_save_dir("vm_flow");
    let store = JsonSaveStore::new(&save_dir);
    let mut vm = LcseVm::new(Arc::clone(&vfs), Some(store.clone())).expect("初始化 VM 失败");

    // 1. 驱动 INIT 完整执行直至抵达 _title000 标题界面 WaitClickableMap
    let mut reached_title_menu = false;
    let mut suppressed_startup_prompt = false;
    for _ in 0..200 {
        vm.step(5_000, 100).expect("VM 执行 INIT→标题失败");
        for ev in vm.stage.drain_events() {
            if matches!(ev, VmEvent::StartupFullscreenPromptSuppressed) {
                suppressed_startup_prompt = true;
            }
        }
        if vm.current_script_name().eq_ignore_ascii_case("_title000")
            && matches!(vm.yield_state(), VmYield::WaitClickableMap(_))
        {
            reached_title_menu = true;
            break;
        }
        // 自动跳过标题前的淡入转场或点击等待
        if matches!(
            vm.yield_state(),
            VmYield::GraphicEffect { .. } | VmYield::WaitClickOrTime { .. }
        ) {
            vm.submit_click();
        }
    }
    assert!(
        suppressed_startup_prompt,
        "INIT 首次启动必须静默屏蔽 PC 全屏询问弹窗"
    );
    assert!(reached_title_menu, "VM 应顺利从 INIT 抵达 _title000 主菜单");
    assert_eq!(vm.stage.main_stage.layers.len(), 17);
    assert_eq!(vm.stage.main_stage.masks.len(), 17);
    assert_eq!(vm.stage.msg_windows.len(), 5);
    assert_eq!(vm.stage.audio_channels.len(), 11);
    assert_eq!(vm.stage.sys_buttons.len(), 10);
    assert!(
        vm.stage.should_force_4x3_fit(),
        "标题全屏 UI 态必须自动回退 4:3 原比例居中"
    );

    // 2. 测试从标题页进入原生设置页(_SB_RClickButton -> RCLICK, index=3)，在设置页点击「全屏」(index=5) 和「窗口」(index=6) 接管 SC 66
    let initial_mode = vm.ios_options.display_mode;
    assert_eq!(initial_mode, DisplayMode::Fit4x3Center);
    assert!(vm.submit_clickable_choice(3));
    let mut reached_title_config = false;
    for _ in 0..100 {
        vm.step(5_000, 50).expect("从标题进入 RCLICK 设置页失败");
        if vm.current_script_name().eq_ignore_ascii_case("RCLICK")
            && matches!(vm.yield_state(), VmYield::WaitClickableMap(_))
        {
            reached_title_config = true;
            break;
        }
        if matches!(vm.yield_state(), VmYield::GraphicEffect { .. }) {
            vm.submit_click();
        }
    }
    assert!(reached_title_config, "标题按钮 3 应经 _SB_RClickButton 进入 RCLICK 设置页");

    // 点击 RCLICK 热区 index=5（原「全屏」-> 接管为 FillCropBottomAligned）
    assert!(vm.submit_clickable_choice(5));
    let mut saw_fill_mode = false;
    for _ in 0..80 {
        vm.step(5_000, 50).expect("设置页切全屏失败");
        for ev in vm.stage.drain_events() {
            if ev == VmEvent::DisplayModeChanged(DisplayMode::FillCropBottomAligned) {
                saw_fill_mode = true;
            }
        }
        if matches!(vm.yield_state(), VmYield::WaitClickableMap(_)) {
            break;
        }
        if matches!(vm.yield_state(), VmYield::GraphicEffect { .. }) {
            vm.submit_click();
        }
    }
    assert!(saw_fill_mode, "RCLICK index=5 必须通过 SC 66 接管为 FillCropBottomAligned");
    assert_eq!(
        vm.ios_options.display_mode,
        DisplayMode::FillCropBottomAligned
    );

    // 右键从设置页返回标题
    assert!(vm.submit_rclick().expect("从设置页右键返回标题失败"));
    for _ in 0..100 {
        vm.step(5_000, 50).expect("从设置页返回标题失败");
        if vm.current_script_name().eq_ignore_ascii_case("_title000")
            && matches!(vm.yield_state(), VmYield::WaitClickableMap(_))
        {
            break;
        }
        if matches!(
            vm.yield_state(),
            VmYield::GraphicEffect { .. } | VmYield::WaitTimer { .. }
        ) {
            vm.submit_click();
        }
    }
    assert!(vm.current_script_name().eq_ignore_ascii_case("_title000"));

    // 3. 测试「结束游戏」改为「返回标题」（_TITLE000 热区 index=4 -> 确认框点 Yes -> HALT 重定向回标题）
    assert!(vm.submit_clickable_choice(4));
    let mut saw_exit_msgbox = false;
    let mut saw_redirect_to_title = false;
    for _ in 0..100 {
        vm.step(2_000, 50).expect("退出接管路径失败");
        for ev in vm.stage.drain_events() {
            if ev == VmEvent::ExitRedirectedToTitle {
                saw_redirect_to_title = true;
            }
        }
        if matches!(vm.yield_state(), VmYield::MsgBox(_)) {
            saw_exit_msgbox = true;
            assert!(vm.submit_msgbox_result(true));
        } else if saw_redirect_to_title
            && vm.current_script_name().eq_ignore_ascii_case("_title000")
            && matches!(vm.yield_state(), VmYield::WaitClickableMap(_))
        {
            break;
        } else if matches!(
            vm.yield_state(),
            VmYield::GraphicEffect { .. } | VmYield::WaitClickOrTime { .. }
        ) {
            vm.submit_click();
        }
    }
    assert!(saw_exit_msgbox, "点击退出应弹出确认请求");
    assert!(saw_redirect_to_title, "确认退出应被接管为安全返回标题而非进程终止");
    assert_ne!(*vm.yield_state(), VmYield::Halted);

    // 4. 点击「开始新游戏」(index=0) -> 推进至子脚本首句对白（验证调用栈、975 简体中文、ADV 非 UI 回退）
    assert!(vm.submit_clickable_choice(0));
    let mut reached_story_message = false;
    for _ in 0..300 {
        vm.step(5_000, 100).expect("进入新游戏推文失败");
        match vm.yield_state() {
            VmYield::Message(m) if !m.full_decoded_text.trim().is_empty() && m.waiting_click => {
                reached_story_message = true;
                break;
            }
            VmYield::GraphicEffect { .. } | VmYield::WaitClickOrTime { .. } => {
                vm.submit_click();
            }
            VmYield::WaitClickableMap(_) => {
                // 若经过路线/序章选择支则选第 0 项
                vm.submit_clickable_choice(0);
            }
            _ => {}
        }
    }
    assert!(reached_story_message, "应成功推进至剧情首句对白");
    assert!(
        vm.call_stack_depth() >= 1,
        "剧情脚本应运行在 __MainStream 压栈子脚本帧内"
    );
    assert!(
        !vm.stage.should_force_4x3_fit(),
        "ADV 正常推文态不应强退 4:3，应允许填满模式底对齐"
    );

    // 5. 在子脚本对白中通过右键进入 RCLICK 设置菜单再返回，校验双舞台上下文隔离与零残留
    let saved_script_before_rc = vm.current_script_name().to_string();
    let saved_pc_before_rc = vm.pc();
    let saved_main_layers_count = vm.stage.main_stage.layers.len();
    assert!(vm.submit_rclick().expect("右键进入 RCLICK 失败"));
    assert!(vm.stage.in_rclick_menu);
    let mut reached_rclick_menu = false;
    for _ in 0..100 {
        vm.step(5_000, 50).expect("驱动 RCLICK 设置页失败");
        if vm.current_script_name().eq_ignore_ascii_case("RCLICK")
            && matches!(vm.yield_state(), VmYield::WaitClickableMap(_))
        {
            reached_rclick_menu = true;
            break;
        }
        if matches!(vm.yield_state(), VmYield::GraphicEffect { .. }) {
            vm.submit_click();
        }
    }
    assert!(reached_rclick_menu, "RCLICK 设置页应成功构建 88 项热区并等待操作");
    assert!(
        vm.stage.should_force_4x3_fit(),
        "RCLICK 设置页必须自动回退 4:3 原比例居中"
    );
    assert_eq!(
        vm.stage.rclick_stage.layers.len(),
        2,
        "RCLICK 应使用独立 2 槽子舞台，不破坏主舞台 17 图层"
    );
    assert_eq!(vm.stage.main_stage.layers.len(), saved_main_layers_count);

    // 右键退出 RCLICK 设置页，验证 SC 85 恢复主舞台并精准返回原脚本 PC
    assert!(vm.submit_rclick().expect("右键关闭 RCLICK 失败"));
    for _ in 0..100 {
        vm.step(5_000, 50).expect("退出 RCLICK 恢复主舞台失败");
        if !vm.stage.in_rclick_menu {
            break;
        }
        if matches!(vm.yield_state(), VmYield::GraphicEffect { .. }) {
            vm.submit_click();
        }
    }
    assert!(!vm.stage.in_rclick_menu);
    assert_eq!(vm.current_script_name(), saved_script_before_rc);
    assert_eq!(vm.pc(), saved_pc_before_rc);

    // 6. 独立 JSON 存读档往返（在子脚本调用栈内写入第 9 页最后一槽 slot 89，新 VM 加载并继续推文实测还原）
    vm.set_timestamp_label("12/12 04:30");
    let snap = vm.capture_save_slot(89);
    store.save_slot(&snap).expect("写入槽 89 JSON 失败");
    vm.persist_global_json().expect("写入全局 JSON 失败");

    let mut vm2 = LcseVm::new(Arc::clone(&vfs), Some(store.clone())).expect("重建 VM2 失败");
    let loaded_snap = store.load_slot(89).expect("读取槽 89 JSON 失败");
    vm2.restore_save_slot(&loaded_snap).expect("恢复槽 89 失败");
    assert_eq!(vm2.current_script_name(), snap.script_name);
    assert_eq!(vm2.pc(), snap.pc);
    assert_eq!(vm2.call_stack_depth(), snap.call_stack.len());
    assert_eq!(vm2.stage.main_stage.layers.len(), 17);
    // 推进 vm2 验证从语句起点恢复后能够完整重现当前句而不栈下溢
    let mut restored_msg_ok = false;
    for _ in 0..50 {
        vm2.step(2_000, 100).expect("读档后继续执行失败");
        if matches!(vm2.yield_state(), VmYield::Message(m) if m.waiting_click) {
            restored_msg_ok = true;
            break;
        }
    }
    assert!(restored_msg_ok, "读档后应从语句起点完整重现当前对白句");

    // 7. 一键全 CG / 回想解锁视图开关核验（不破坏原始 COM 数据）
    assert_eq!(vm2.memory.common_int[99], 0);
    assert_eq!(vm2.read_common_int_effective(99), 0);
    assert_eq!(vm2.read_common_int_effective(738), 0);
    vm2.set_unlock_all_view(true).expect("开启全解锁视图失败");
    assert_eq!(vm2.read_common_int_effective(95), 1);
    assert_eq!(vm2.read_common_int_effective(99), 1);
    assert_eq!(vm2.read_common_int_effective(737), 1);
    assert_eq!(vm2.read_common_int_effective(738), 1);
    assert_eq!(vm2.read_common_int_effective(797), 1);
    assert_eq!(
        vm2.memory.common_int[99], 0,
        "全解锁视图开关绝不可破坏底层原始进度"
    );
    vm2.set_unlock_all_view(false).expect("关闭全解锁视图失败");
    assert_eq!(vm2.read_common_int_effective(99), 0);
    assert_eq!(vm2.read_common_int_effective(738), 0);

    // 8. 7 角色 0 档禁播逻辑校验
    assert_eq!(effective_voice_gain_db(100, 0), None);
    assert_eq!(effective_voice_gain_db(0, 100), None);

    let _ = std::fs::remove_dir_all(&save_dir);
}

/// 全量资产重度扫雷测试（3,521 PNG + 234 WAV，多线程并行，耗时 >30s 故标记 #[ignore]）。
#[test]
#[ignore]
fn heavy_full_pack_parallel_asset_sweep() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    let png_names: Vec<String> = vfs
        .body_pack()
        .entries()
        .iter()
        .filter(|e| e.entry_type == EntryType::Png)
        .map(|e| e.name.clone())
        .collect();
    let wav_names: Vec<String> = vfs
        .sound_pack()
        .entries()
        .iter()
        .filter(|e| e.entry_type == EntryType::Wav)
        .map(|e| e.name.clone())
        .collect();

    assert_eq!(png_names.len(), 3_521);
    assert_eq!(wav_names.len(), 234);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let chunk_sz = png_names.len().div_ceil(threads);
    std::thread::scope(|s| {
        for chunk in png_names.chunks(chunk_sz) {
            let vfs_ref = &vfs;
            s.spawn(move || {
                for name in chunk {
                    let raw = vfs_ref.get_png_bytes(name).unwrap();
                    let img = decode_png_rgba(raw)
                        .unwrap_or_else(|e| panic!("PNG 解码失败 {name}: {e}"));
                    assert!(img.width > 0 && img.height > 0);
                }
            });
        }
        let vfs_ref = &vfs;
        s.spawn(move || {
            for name in &wav_names {
                let (raw, _) = vfs_ref.get_sound_bytes(name).unwrap();
                let pcm = decode_wav_to_pcm16(raw)
                    .unwrap_or_else(|e| panic!("WAV 解码失败 {name}: {e}"));
                assert!(!pcm.samples.is_empty());
            }
        });
    });
}
