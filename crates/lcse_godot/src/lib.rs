//! `lcse_godot` — ダークロード ERE (LC-ScriptEngine 1.661) Godot 4.3 GDExtension 桥接层。
//!
//! 严格遵守架构红线：
//! - 同时编译为 `cdylib`（本地 Windows PC 1:1 联调 `.dll`）与 `staticlib`（iOS arm64 `.a`）
//! - 单向数据流（No Double State）：Rust 核心维护唯一真相源，Godot 层仅消费脏标记与事件流
//! - 防火墙保护：所有 `#[func]` 强制包裹 `std::panic::catch_unwind`，杜绝跨 FFI 崩溃
//! - 内存红线：纹理 LRU ≤ 128 MiB，SE LRU ≤ 16 MiB，语音不入缓存播完即释，单块纹理切片 ≤ 2048px

#![allow(clippy::result_large_err)]

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;

use godot::prelude::*;
use lcse_core::{
    crop_sub_image, decode_wav_to_pcm16, effective_voice_gain_db, is_valid_ogg, slice_image_safe,
    AudioBus, DisplayMode, EntryType, GameVfs, GraphicEffectKind, JsonSaveStore, LcseVm,
    SeAudioCache, TextureCache, VmEvent, VmYield, MAX_TEXTURE_TILE_DIM, SE_LRU_MAX_BYTES,
    TEXTURE_LRU_MAX_BYTES,
};

struct LcseGdExtension;

#[gdextension]
unsafe impl ExtensionLibrary for LcseGdExtension {}

/// 运行时会话（严格封装唯一真相源与有界缓存）。
struct RuntimeSession {
    vfs: Arc<GameVfs>,
    vm: LcseVm,
    texture_cache: TextureCache,
    se_cache: SeAudioCache,
}

/// 运行时默认纹理 LRU 预算（32 MiB，远低于 128 MiB 红线，足以全覆盖 17 个 800×600 活跃图层并保 iPhone 8P 极低内存水位）。
const RUNTIME_TEXTURE_CACHE_BYTES: usize = 32 * 1024 * 1024;

impl RuntimeSession {
    fn open(asset_dir: PathBuf, save_dir: PathBuf) -> Result<Self, String> {
        let vfs = Arc::new(GameVfs::open(&asset_dir).map_err(|e| e.to_string())?);
        let save_store = JsonSaveStore::new(save_dir);
        let vm = LcseVm::new(Arc::clone(&vfs), Some(save_store)).map_err(|e| e.to_string())?;
        Ok(Self {
            vfs,
            vm,
            texture_cache: TextureCache::new(RUNTIME_TEXTURE_CACHE_BYTES.min(TEXTURE_LRU_MAX_BYTES)),
            se_cache: SeAudioCache::new(SE_LRU_MAX_BYTES),
        })
    }
}

/// 暴露给 Godot 4.3 的核心引擎桥接对象。
#[derive(GodotClass)]
#[class(base = RefCounted)]
pub struct LcseEngine {
    base: Base<RefCounted>,
    session: Option<RuntimeSession>,
    last_error: String,
}

#[godot_api]
impl IRefCounted for LcseEngine {
    fn init(base: Base<RefCounted>) -> Self {
        Self {
            base,
            session: None,
            last_error: String::new(),
        }
    }
}

impl LcseEngine {
    /// 统一 `catch_unwind` 防火墙，任何 Rust panic 均记录到 `last_error` 并安全返回默认值。
    fn guarded<T, F>(&mut self, fallback: T, f: F) -> T
    where
        F: FnOnce(&mut Self) -> T,
    {
        match catch_unwind(AssertUnwindSafe(|| f(self))) {
            Ok(val) => val,
            Err(payload) => {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "未知 Rust panic".to_string()
                };
                self.last_error = format!("FFI panic 已拦截: {msg}");
                godot_error!("[lcse_godot] {}", self.last_error);
                fallback
            }
        }
    }

    fn record_err(&mut self, msg: impl Into<String>) {
        self.last_error = msg.into();
    }
}

#[godot_api]
impl LcseEngine {
    /// 挂载只读游戏资产目录与独立 JSON 存档目录，初始化 VM 并载入 `INIT`。
    #[func]
    fn mount_game(&mut self, asset_dir: GString, save_dir: GString) -> bool {
        self.guarded(false, |this| {
            this.last_error.clear();
            let asset_path = PathBuf::from(asset_dir.to_string());
            let save_path = PathBuf::from(save_dir.to_string());
            match RuntimeSession::open(asset_path, save_path) {
                Ok(sess) => {
                    this.session = Some(sess);
                    true
                }
                Err(err) => {
                    this.record_err(err);
                    this.session = None;
                    false
                }
            }
        })
    }

    /// 卸载当前会话，立即释放 mmap 句柄与全部纹理/SE LRU 缓存。
    #[func]
    fn unmount_game(&mut self) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.texture_cache.clear();
                sess.se_cache.clear();
            }
            this.session = None;
        });
    }

    /// 是否已成功挂载游戏资产与 VM。
    #[func]
    fn is_mounted(&mut self) -> bool {
        self.guarded(false, |this| this.session.is_some())
    }

    /// 获取最近一次错误信息。
    #[func]
    fn get_last_error(&mut self) -> GString {
        self.guarded(GString::new(), |this| GString::from(this.last_error.as_str()))
    }

    /// 注入真实存档时间戳标签（如 `"12/12 04:30"`）。
    #[func]
    fn set_timestamp_label(&mut self, label: GString) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.vm.set_timestamp_label(label.to_string());
            }
        });
    }

    /// 推进虚拟机（先推异步协程，再执行最多 `max_ops` 条字节码），返回当前挂起态名称。
    #[func]
    fn step(&mut self, max_ops: i32, dt_ms: i32) -> GString {
        self.guarded(GString::from("error"), |this| {
            let Some(sess) = this.session.as_mut() else {
                this.record_err("VM 尚未挂载");
                return GString::from("unmounted");
            };
            let ops = max_ops.max(1) as usize;
            let dt = dt_ms.max(0) as u32;
            match sess.vm.step(ops, dt) {
                Ok(yield_state) => GString::from(yield_kind_name(yield_state)),
                Err(err) => {
                    this.record_err(format!("VM 执行异常: {err}"));
                    godot_error!("[lcse_godot] {}", this.last_error);
                    GString::from("error")
                }
            }
        })
    }

    /// 一次性消费全部未读 VM 事件队列（单向数据流）。
    #[func]
    fn drain_events(&mut self) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_mut() else {
                return out;
            };
            for ev in sess.vm.stage.drain_events() {
                let d = vm_event_to_dict(ev);
                out.push(&d);
            }
            out
        })
    }

    /// 拉取并清零增量脏标记。
    #[func]
    fn take_dirty_flags(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            let Some(sess) = this.session.as_mut() else {
                return d;
            };
            let flags = sess.vm.stage.dirty.clone();
            sess.vm.stage.dirty.clear();
            d.set("any", flags.any());
            d.set("layers", flags.layers);
            d.set("messages", flags.messages);
            d.set("audio", flags.audio);
            d.set("sys_buttons", flags.sys_buttons);
            d.set("clickable_map", flags.clickable_map);
            d.set("save_load_map", flags.save_load_map);
            d.set("backlog", flags.backlog);
            d.set("display_mode", flags.display_mode);
            d.set("message_box_hidden", flags.message_box_hidden);
            d
        })
    }

    /// 获取当前舞台与引擎核心状态摘要（唯一真相源只读投影）。
    #[func]
    fn get_stage_summary(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            let Some(sess) = this.session.as_ref() else {
                d.set("mounted", false);
                return d;
            };
            let vm = &sess.vm;
            let st = &vm.stage;
            d.set("mounted", true);
            d.set("script_name", vm.current_script_name());
            d.set("pc", vm.pc() as i64);
            d.set("call_stack_depth", vm.call_stack_depth() as i64);
            d.set("yield_kind", yield_kind_name(vm.yield_state()));
            d.set("in_rclick_menu", st.in_rclick_menu);
            d.set("should_force_4x3_fit", st.should_force_4x3_fit());
            d.set("display_mode", vm.ios_options.display_mode.to_com3());
            d.set("skip_active", st.skip_active);
            d.set("auto_active", st.auto_active);
            d.set("message_box_hidden", st.message_box_hidden);
            d.set("backlog_visible", st.backlog.visible);
            d.set("sidebar_collapsed", vm.ios_options.sidebar_collapsed);
            d.set(
                "unlock_all_view",
                vm.ios_options.unlock_all_cg_and_recollection,
            );
            d.set("rclick_enabled", st.rclick_enabled);
            d.set("window_title", st.window_title.as_str());
            d.set("main_layer_count", st.main_stage.layers.len() as i64);
            d.set("rclick_layer_count", st.rclick_stage.layers.len() as i64);
            d.set("texture_cache_bytes", sess.texture_cache.current_bytes() as i64);
            d.set("texture_cache_max_bytes", sess.texture_cache.max_bytes() as i64);
            d.set("se_cache_bytes", sess.se_cache.current_bytes() as i64);
            d.set("se_cache_max_bytes", sess.se_cache.max_bytes() as i64);

            // 若当前在转场动画中，导出归一化进度供 Shader 使用
            if let VmYield::GraphicEffect {
                kind,
                duration_ms,
                elapsed_ms,
            } = vm.yield_state()
            {
                let progress = if *duration_ms == 0 {
                    1.0f64
                } else {
                    ((*elapsed_ms as f64) / (*duration_ms as f64)).clamp(0.0, 1.0)
                };
                d.set("effect_active", true);
                d.set("effect_progress", progress);
                match kind {
                    GraphicEffectKind::ImmediateFlush => {
                        d.set("effect_mode", "immediate");
                        d.set("effect_mask_layer", -1i64);
                    }
                    GraphicEffectKind::Crossfade { .. } => {
                        d.set("effect_mode", "crossfade");
                        d.set("effect_mask_layer", -1i64);
                    }
                    GraphicEffectKind::RuleMaskFade { mask_layer, .. } => {
                        d.set("effect_mode", "rule_mask");
                        d.set("effect_mask_layer", *mask_layer as i64);
                    }
                }
            } else {
                d.set("effect_active", false);
                d.set("effect_progress", 1.0f64);
                d.set("effect_mode", "none");
                d.set("effect_mask_layer", -1i64);
            }

            // 若当前在 MsgBox 模态确认中，导出弹窗内容
            if let VmYield::MsgBox(mb) = vm.yield_state() {
                let mut m = Dictionary::new();
                m.set("active", true);
                m.set("title", mb.title.as_str());
                m.set("text", mb.text.as_str());
                m.set("msg_type", mb.msg_type);
                d.set("msgbox", m);
            } else {
                let mut m = Dictionary::new();
                m.set("active", false);
                d.set("msgbox", m);
            }

            d
        })
    }

    /// 获取主舞台（17 槽）或 RClick 子舞台（2 槽）的全部图层状态快照。
    #[func]
    fn get_layers_state(&mut self, rclick_stage: bool) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_ref() else {
                return out;
            };
            let ctx = if rclick_stage {
                &sess.vm.stage.rclick_stage
            } else {
                &sess.vm.stage.main_stage
            };
            let msg_hidden = sess.vm.stage.message_box_hidden;
            for (idx, layer) in ctx.layers.iter().enumerate() {
                let mut d = Dictionary::new();
                let img_name = layer.image_name.as_deref().unwrap_or("");
                let mask_name = if layer.mask_slot >= 0 {
                    ctx.masks
                        .get(layer.mask_slot as usize)
                        .and_then(|m| m.image_name.as_deref())
                        .unwrap_or("")
                } else {
                    ""
                };
                let effective_visible = layer.visible
                    && !img_name.is_empty()
                    && !(msg_hidden && layer.hide_with_msg && !rclick_stage);
                let render_key = format!(
                    "{}|{}|{},{},{},{}",
                    img_name, mask_name, layer.src_x, layer.src_y, layer.src_w, layer.src_h
                );
                d.set("index", idx as i64);
                d.set("image_name", img_name);
                d.set("mask_name", mask_name);
                d.set("visible", effective_visible);
                d.set("x", layer.x);
                d.set("y", layer.y);
                d.set("src_x", layer.src_x);
                d.set("src_y", layer.src_y);
                d.set("src_w", layer.src_w);
                d.set("src_h", layer.src_h);
                d.set("mask_slot", layer.mask_slot);
                d.set("hide_with_msg", layer.hide_with_msg);
                d.set("render_key", render_key.as_str());
                out.push(&d);
            }
            out
        })
    }

    /// 在 Rust 侧按需解码、执行 RGB+Mask 预合成、子矩形裁切并安全切分为 `≤2048px` 的 RGBA8 切片列表。
    ///
    /// 即使整张请求 `_OKM_EDIT_CHIP` (`552×8434`)，也会自动切分为 5 块 `≤2048px` 子块，杜绝 GLES3 8192px 越界。
    #[func]
    fn load_layer_tiles(
        &mut self,
        image_name: GString,
        mask_name: GString,
        src_x: i32,
        src_y: i32,
        src_w: i32,
        src_h: i32,
    ) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_mut() else {
                return out;
            };
            let main_s = image_name.to_string();
            if main_s.is_empty() {
                return out;
            }
            let mask_s = mask_name.to_string();
            let mask_opt = if mask_s.is_empty() {
                None
            } else {
                Some(mask_s.as_str())
            };

            let loaded = match sess.texture_cache.get_or_load(&sess.vfs, &main_s, mask_opt) {
                Ok(img) => img,
                Err(err) => {
                    this.record_err(format!("纹理加载失败 ({main_s}): {err}"));
                    return out;
                }
            };

            // 若指定合法子区域则先精准裁切，否则对整图进行安全切片
            let tiles = if src_w > 0 && src_h > 0 {
                let cropped = crop_sub_image(
                    &loaded,
                    src_x.max(0) as u32,
                    src_y.max(0) as u32,
                    src_w as u32,
                    src_h as u32,
                );
                slice_image_safe(&cropped, MAX_TEXTURE_TILE_DIM)
            } else {
                slice_image_safe(&loaded, MAX_TEXTURE_TILE_DIM)
            };

            for tile in tiles {
                if tile.image.width == 0 || tile.image.height == 0 {
                    continue;
                }
                let mut d = Dictionary::new();
                d.set("origin_x", tile.origin_x as i64);
                d.set("origin_y", tile.origin_y as i64);
                d.set("width", tile.image.width as i64);
                d.set("height", tile.image.height as i64);
                d.set("rgba", PackedByteArray::from(tile.image.pixels.as_slice()));
                out.push(&d);
            }
            out
        })
    }

    /// 加载指定规则图层的灰度转场纹理（用于 `RuleMaskFade` Shader）。
    #[func]
    fn load_rule_mask_image(&mut self, layer_idx: i32) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            d.set("ok", false);
            let Some(sess) = this.session.as_mut() else {
                return d;
            };
            let img_name = sess
                .vm
                .stage
                .active_stage()
                .layers
                .get(layer_idx.max(0) as usize)
                .and_then(|l| l.image_name.clone())
                .or_else(|| {
                    sess.vm
                        .stage
                        .main_stage
                        .layers
                        .get(layer_idx.max(0) as usize)
                        .and_then(|l| l.image_name.clone())
                });
            let Some(name) = img_name else {
                return d;
            };
            if let Ok(img) = sess.texture_cache.get_or_load(&sess.vfs, &name, None) {
                if img.width <= MAX_TEXTURE_TILE_DIM && img.height <= MAX_TEXTURE_TILE_DIM {
                    d.set("ok", true);
                    d.set("width", img.width as i64);
                    d.set("height", img.height as i64);
                    d.set("rgba", PackedByteArray::from(img.pixels.as_slice()));
                }
            }
            d
        })
    }

    /// 获取全部 5 个消息窗口的排版配置与当前可见文本。
    #[func]
    fn get_msg_windows_state(&mut self) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_ref() else {
                return out;
            };
            for (idx, win) in sess.vm.stage.msg_windows.iter().enumerate() {
                let mut d = Dictionary::new();
                d.set("index", idx as i64);
                d.set("font_size", win.font_size);
                d.set("shadow", win.shadow);
                d.set("outline", win.outline);
                d.set("color_r", win.color.0 as i64);
                d.set("color_g", win.color.1 as i64);
                d.set("color_b", win.color.2 as i64);
                d.set("shadow_r", win.shadow_color.0 as i64);
                d.set("shadow_g", win.shadow_color.1 as i64);
                d.set("shadow_b", win.shadow_color.2 as i64);
                d.set("shadow_ox", win.shadow_offset.0);
                d.set("shadow_oy", win.shadow_offset.1);
                d.set("rect_x", win.rect.0);
                d.set("rect_y", win.rect.1);
                d.set("rect_w", win.rect.2);
                d.set("rect_h", win.rect.3);
                d.set("inner_x", win.inner_rect.0);
                d.set("inner_y", win.inner_rect.1);
                d.set("inner_w", win.inner_rect.2);
                d.set("inner_h", win.inner_rect.3);
                d.set("line_space", win.line_space);
                d.set("visible_text", win.visible_text.as_str());
                d.set("waiting_click", win.waiting_click);
                out.push(&d);
            }
            out
        })
    }

    /// 获取常驻 HUD 系统按钮状态（10 槽及贴图图层来源）。
    #[func]
    fn get_sys_buttons_state(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            let mut arr = Array::<Dictionary>::new();
            let Some(sess) = this.session.as_ref() else {
                d.set("buttons", arr);
                return d;
            };
            let st = &sess.vm.stage;
            let (layer_img, layer_mask) = st
                .main_stage
                .layers
                .get(st.sys_btn_layer)
                .map(|l| {
                    let img = l.image_name.as_deref().unwrap_or("");
                    let mask = if l.mask_slot >= 0 {
                        st.main_stage
                            .masks
                            .get(l.mask_slot as usize)
                            .and_then(|m| m.image_name.as_deref())
                            .unwrap_or("")
                    } else {
                        ""
                    };
                    (img, mask)
                })
                .unwrap_or(("", ""));
            d.set("layer_index", st.sys_btn_layer as i64);
            d.set("layer_image", layer_img);
            d.set("layer_mask", layer_mask);
            d.set(
                "visible_global",
                !st.in_rclick_menu
                    && !st.message_box_hidden
                    && !st.backlog.visible
                    && st.active_stage().clickable_map.is_none()
                    && st.active_stage().save_load_map.is_none(),
            );
            for btn in &st.sys_buttons {
                // 严格对齐 lcsebody.exe 0x46daf0 / 0x46dbe0：!enabled->sx, enabled->sx+w, hover->sx+2*w
                let hovered = st.sys_btn_hovered_id == Some(btn.id) && btn.enabled;
                let draw_sx = if !btn.enabled {
                    btn.sx
                } else if hovered {
                    btn.sx + btn.w * 2
                } else {
                    btn.sx + btn.w
                };
                let mut b = Dictionary::new();
                b.set("id", btn.id as i64);
                b.set("visible", btn.visible);
                b.set("enabled", btn.enabled);
                b.set("hovered", hovered);
                b.set("x", btn.x);
                b.set("y", btn.y);
                b.set("sx", draw_sx);
                b.set("sy", btn.sy);
                b.set("w", btn.w);
                b.set("h", btn.h);
                b.set("callback_script", btn.callback_script.as_str());
                arr.push(&b);
            }
            d.set("buttons", arr);
            d
        })
    }

    /// 获取当前活跃热区（ClickableMap 或 SaveLoadMap）的悬停高亮贴图切块信息。
    #[func]
    fn get_hover_highlight_state(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            d.set("active", false);
            let Some(sess) = this.session.as_ref() else {
                return d;
            };
            let ctx = sess.vm.stage.active_stage();
            let resolve_chip = |chip_layer: i32| -> (&str, &str) {
                if chip_layer < 0 {
                    return ("", "");
                }
                let layer_opt = ctx
                    .layers
                    .get(chip_layer as usize)
                    .or_else(|| sess.vm.stage.main_stage.layers.get(chip_layer as usize));
                let Some(l) = layer_opt else {
                    return ("", "");
                };
                let img = l.image_name.as_deref().unwrap_or("");
                let mask = if l.mask_slot >= 0 {
                    ctx.masks
                        .get(l.mask_slot as usize)
                        .or_else(|| sess.vm.stage.main_stage.masks.get(l.mask_slot as usize))
                        .and_then(|m| m.image_name.as_deref())
                        .unwrap_or("")
                } else {
                    ""
                };
                (img, mask)
            };

            if let Some(map) = &ctx.clickable_map {
                if let Some(idx) = map.hovered_index {
                    if let Some(item) = map.items.get(idx) {
                        let (img, mask) = resolve_chip(map.chip_layer);
                        if !img.is_empty()
                            && item.enabled
                            && item.sx >= 0
                            && item.sy >= 0
                            && item.w > 0
                            && item.h > 0
                        {
                            // 对齐 lcsebody.exe 0x43d829 / 0x44f1c4：state=2 悬停态取 sx + w * 2
                            d.set("active", true);
                            d.set("image_name", img);
                            d.set("mask_name", mask);
                            d.set("x", item.x);
                            d.set("y", item.y);
                            d.set("sx", item.sx + item.w * 2);
                            d.set("sy", item.sy);
                            d.set("w", item.w);
                            d.set("h", item.h);
                            d.set("index", idx as i64);
                            return d;
                        }
                    }
                }
            }
            if let Some(map) = &ctx.save_load_map {
                if let Some(idx) = map.hovered_index {
                    if let Some(item) = map.items.get(idx) {
                        // 对齐 lcsebody.exe 0x469c48：存档槽 (is_slot==true) 由 DrawSlot 绘制，严禁切 _sl_chip
                        if !item.is_slot {
                            let (img, mask) = resolve_chip(map.chip_layer);
                            if !img.is_empty()
                                && item.enabled
                                && item.sx >= 0
                                && item.sy >= 0
                                && item.w > 0
                                && item.h > 0
                            {
                                d.set("active", true);
                                d.set("image_name", img);
                                d.set("mask_name", mask);
                                d.set("x", item.x);
                                d.set("y", item.y);
                                d.set("sx", item.sx + item.w * 2);
                                d.set("sy", item.sy);
                                d.set("w", item.w);
                                d.set("h", item.h);
                                d.set("index", idx as i64);
                                return d;
                            }
                        }
                    }
                }
            }
            d
        })
    }

    /// 导出当前活跃 `ClickableMap` 的全部热区（用于调试覆盖层或自动化真实坐标点击）。
    #[func]
    fn get_clickable_items_state(&mut self) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_ref() else {
                return out;
            };
            if let Some(map) = &sess.vm.stage.active_stage().clickable_map {
                for (idx, item) in map.items.iter().enumerate() {
                    let mut d = Dictionary::new();
                    d.set("index", idx as i64);
                    d.set("x", item.x);
                    d.set("y", item.y);
                    d.set("w", item.w);
                    d.set("h", item.h);
                    d.set("enabled", item.enabled);
                    out.push(&d);
                }
            }
            out
        })
    }

    /// 导出当前活跃 `SaveLoadMap` 的槽位几何坐标与独立 JSON 存档摘要。
    #[func]
    fn get_saveload_ui_state(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            d.set("active", false);
            let mut items_arr = Array::<Dictionary>::new();
            let Some(sess) = this.session.as_ref() else {
                d.set("items", items_arr);
                return d;
            };
            let Some(sl) = &sess.vm.stage.active_stage().save_load_map else {
                d.set("items", items_arr);
                return d;
            };
            d.set("active", true);
            d.set("is_save_mode", sl.is_save_mode);
            d.set("win_id", sl.win_id as i64);

            // 预拉本页摘要映射
            let mut page_cache: std::collections::HashMap<usize, lcse_core::SaveSlotSummary> =
                std::collections::HashMap::new();
            for item in &sl.items {
                if item.is_slot && item.slot_index >= 0 {
                    let page = (item.slot_index as usize) / lcse_core::SLOTS_PER_PAGE;
                    if !page_cache.contains_key(&(item.slot_index as usize)) {
                        for s in sess.vm.list_save_page(page) {
                            page_cache.insert(s.slot_index, s);
                        }
                    }
                }
            }

            for (idx, item) in sl.items.iter().enumerate() {
                let mut it = Dictionary::new();
                it.set("index", idx as i64);
                it.set("is_slot", item.is_slot);
                it.set("slot_index", item.slot_index);
                it.set("x", item.x);
                it.set("y", item.y);
                it.set("w", item.w);
                it.set("h", item.h);
                it.set("enabled", item.enabled);
                it.set("hovered", sl.hovered_index == Some(idx));
                if item.is_slot && item.slot_index >= 0 {
                    if let Some(summary) = page_cache.get(&(item.slot_index as usize)) {
                        it.set("exists", summary.exists);
                        it.set("timestamp", summary.timestamp.as_str());
                        it.set("summary_text", summary.summary_text.as_str());
                    } else {
                        it.set("exists", false);
                        it.set("timestamp", "");
                        it.set("summary_text", "");
                    }
                }
                items_arr.push(&it);
            }
            d.set("items", items_arr);
            d
        })
    }

    /// 导出当前 Backlog 履历内容。
    #[func]
    fn get_backlog_state(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            let mut entries = Array::<Dictionary>::new();
            let Some(sess) = this.session.as_ref() else {
                d.set("visible", false);
                d.set("entries", entries);
                return d;
            };
            let bl = &sess.vm.stage.backlog;
            let (bg_img, bg_mask) = sess
                .vm
                .stage
                .main_stage
                .layers
                .get(bl.bg_layer)
                .map(|l| {
                    let img = l.image_name.as_deref().unwrap_or("");
                    let mask = if l.mask_slot >= 0 {
                        sess.vm
                            .stage
                            .main_stage
                            .masks
                            .get(l.mask_slot as usize)
                            .and_then(|m| m.image_name.as_deref())
                            .unwrap_or("")
                    } else {
                        ""
                    };
                    (img, mask)
                })
                .unwrap_or(("", ""));
            d.set("visible", bl.visible);
            d.set("scroll_offset", bl.scroll_offset as i64);
            d.set("bg_layer", bl.bg_layer as i64);
            d.set("bg_image", bg_img);
            d.set("bg_mask", bg_mask);
            for (idx, e) in bl.entries.iter().enumerate() {
                let mut row = Dictionary::new();
                row.set("index", idx as i64);
                row.set("text", e.text.as_str());
                row.set("has_voice", e.voice_name.is_some());
                row.set("voice_name", e.voice_name.as_deref().unwrap_or(""));
                entries.push(&row);
            }
            d.set("entries", entries);
            d
        })
    }

    /// 加载音频播放载荷：
    /// - 根目录 BGM / 封包 OGG -> 返回 `{ok: true, kind: "ogg", bytes: PackedByteArray}`
    /// - 封包 WAV（含 32-bit IEEE Float `tag=3`）-> 统一转 PCM16 返回 `{ok: true, kind: "pcm16", sample_rate, channels, source_format_tag, bytes}`
    /// - SE 声道 (1/2/4) 走 ≤16 MiB LRU 缓存；语音声道 (3) 绝不入缓存，播完即释放
    #[func]
    fn load_audio_payload(
        &mut self,
        channel: i32,
        name: GString,
        external_stream: bool,
    ) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            d.set("ok", false);
            let Some(sess) = this.session.as_mut() else {
                d.set("error", "VM 未挂载");
                return d;
            };
            let sname = name.to_string();
            if sname.is_empty() {
                d.set("error", "音频名为空");
                return d;
            }

            // 1. 根目录外置 BGM 流 (bgm01..12.ogg)
            if external_stream {
                if let Some(path) = sess.vfs.find_external_bgm(&sname) {
                    match std::fs::read(path) {
                        Ok(raw) if is_valid_ogg(&raw) => {
                            d.set("ok", true);
                            d.set("kind", "ogg");
                            d.set("bytes", PackedByteArray::from(raw.as_slice()));
                            return d;
                        }
                        Ok(_) => {
                            d.set("error", "BGM 非有效 OGG 头");
                            return d;
                        }
                        Err(e) => {
                            d.set("error", format!("读取 BGM 失败: {e}").as_str());
                            return d;
                        }
                    }
                }
                d.set("error", format!("未找到外置 BGM: {sname}").as_str());
                return d;
            }

            // 2. 封包内音频 (soundPackSEVo: WAV 或 OGG)
            let bus = AudioBus::from_channel(channel.max(0) as usize);
            let (raw_bytes, entry_type) = match sess.vfs.get_sound_bytes(&sname) {
                Ok(pair) => pair,
                Err(e) => {
                    d.set("error", format!("音频资源缺失 ({sname}): {e}").as_str());
                    return d;
                }
            };

            match entry_type {
                EntryType::Wav => {
                    // 仅 SE 声道进入 16 MiB LRU，Voice / Env 不常驻缓存
                    let pcm_res = if bus == AudioBus::Se {
                        sess.se_cache.get_or_load_wav(&sess.vfs, &sname)
                    } else {
                        decode_wav_to_pcm16(raw_bytes).map(Arc::new)
                    };
                    match pcm_res {
                        Ok(pcm) => {
                            let le_bytes = pcm.to_le_bytes();
                            d.set("ok", true);
                            d.set("kind", "pcm16");
                            d.set("sample_rate", pcm.sample_rate as i64);
                            d.set("channels", pcm.channels as i64);
                            d.set("source_format_tag", pcm.source_format_tag as i64);
                            d.set("bytes", PackedByteArray::from(le_bytes.as_slice()));
                        }
                        Err(e) => {
                            d.set("error", format!("WAV 解码失败 ({sname}): {e}").as_str());
                        }
                    }
                }
                EntryType::Ogg => {
                    if is_valid_ogg(raw_bytes) {
                        d.set("ok", true);
                        d.set("kind", "ogg");
                        d.set("bytes", PackedByteArray::from(raw_bytes));
                    } else {
                        d.set("error", format!("非有效 OGG 数据: {sname}").as_str());
                    }
                }
                other => {
                    d.set(
                        "error",
                        format!("意外的音频条目类型: {:?}", other).as_str(),
                    );
                }
            }
            d
        })
    }

    // ==================== 输入与控制接口 ====================

    #[func]
    fn submit_logical_tap(&mut self, x: i32, y: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.submit_logical_tap(x, y) {
                Ok(v) => v,
                Err(e) => {
                    this.record_err(format!("点击处理失败: {e}"));
                    false
                }
            }
        })
    }

    #[func]
    fn update_logical_hover(&mut self, x: i32, y: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            sess.vm.update_logical_hover(x, y)
        })
    }

    #[func]
    fn submit_click(&mut self) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.vm.submit_click();
            }
        });
    }

    #[func]
    fn submit_rclick(&mut self) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.submit_rclick() {
                Ok(v) => v,
                Err(e) => {
                    this.record_err(format!("右键处理失败: {e}"));
                    false
                }
            }
        })
    }

    #[func]
    fn submit_clickable_choice(&mut self, index: i32) -> bool {
        self.guarded(false, |this| {
            this.session
                .as_mut()
                .is_some_and(|s| s.vm.submit_clickable_choice(index))
        })
    }

    #[func]
    fn submit_saveload_choice(&mut self, index: i32) -> bool {
        self.guarded(false, |this| {
            this.session
                .as_mut()
                .is_some_and(|s| s.vm.submit_saveload_choice(index))
        })
    }

    #[func]
    fn submit_msgbox_result(&mut self, yes: bool) -> bool {
        self.guarded(false, |this| {
            this.session
                .as_mut()
                .is_some_and(|s| s.vm.submit_msgbox_result(yes))
        })
    }

    #[func]
    fn trigger_sys_button(&mut self, btn_id: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.trigger_sys_button(btn_id.max(0) as usize) {
                Ok(v) => v,
                Err(e) => {
                    this.record_err(format!("系统按钮触发失败: {e}"));
                    false
                }
            }
        })
    }

    #[func]
    fn set_skip_active(&mut self, active: bool) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.vm.set_skip_active(active);
            }
        });
    }

    #[func]
    fn set_auto_active(&mut self, active: bool) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.vm.set_auto_active(active);
            }
        });
    }

    #[func]
    fn toggle_hide_message_box(&mut self) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.toggle_hide_message_box() {
                Ok(v) => v,
                Err(e) => {
                    this.record_err(format!("隐框切换失败: {e}"));
                    false
                }
            }
        })
    }

    #[func]
    fn open_backlog_shortcut(&mut self) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.open_backlog_shortcut() {
                Ok(v) => v,
                Err(e) => {
                    this.record_err(format!("打开履历失败: {e}"));
                    false
                }
            }
        })
    }

    #[func]
    fn close_backlog(&mut self) -> bool {
        self.guarded(false, |this| {
            this.session.as_mut().is_some_and(|s| s.vm.close_backlog())
        })
    }

    #[func]
    fn scroll_backlog(&mut self, delta: i32) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.vm.scroll_backlog(delta);
            }
        });
    }

    #[func]
    fn replay_backlog_entry(&mut self, entry_idx: i32) -> bool {
        self.guarded(false, |this| {
            this.session
                .as_mut()
                .is_some_and(|s| s.vm.replay_backlog_entry(entry_idx.max(0) as usize))
        })
    }

    /// 切换画面显示模式（`0 = Fit4x3Center`，`1 = FillCropBottomAligned`）。
    #[func]
    fn set_display_mode(&mut self, mode: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.set_display_mode(DisplayMode::from_com3(mode)) {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("切换显示模式失败: {e}"));
                    false
                }
            }
        })
    }

    /// 持久化侧边栏折叠状态。
    #[func]
    fn set_sidebar_collapsed(&mut self, collapsed: bool) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.set_sidebar_collapsed(collapsed) {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("保存侧边栏状态失败: {e}"));
                    false
                }
            }
        })
    }

    /// 一键全 CG / 全回想解锁视图开关（不破坏底层真实进度）。
    #[func]
    fn set_unlock_all_view(&mut self, enabled: bool) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.set_unlock_all_view(enabled) {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("切换全解锁视图失败: {e}"));
                    false
                }
            }
        })
    }

    /// 安全返回标题。
    #[func]
    fn return_to_title(&mut self) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.return_to_title() {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("返回标题失败: {e}"));
                    false
                }
            }
        })
    }

    /// 立即保存到独立 JSON 存档槽 (`0..89`)。
    #[func]
    fn save_slot_now(&mut self, slot_index: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.save_slot_now(slot_index.max(0) as usize) {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("存档失败: {e}"));
                    false
                }
            }
        })
    }

    /// 立即从独立 JSON 存档槽 (`0..89`) 恢复。
    #[func]
    fn load_slot_now(&mut self, slot_index: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.load_slot_now(slot_index.max(0) as usize) {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("读档失败: {e}"));
                    false
                }
            }
        })
    }

    /// 枚举指定页 (`0..9`) 的 10 个存档槽摘要。
    #[func]
    fn list_save_page(&mut self, page: i32) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_ref() else {
                return out;
            };
            for s in sess.vm.list_save_page(page.max(0) as usize) {
                let mut d = Dictionary::new();
                d.set("slot_index", s.slot_index as i64);
                d.set("exists", s.exists);
                d.set("timestamp", s.timestamp.as_str());
                d.set("summary_text", s.summary_text.as_str());
                out.push(&d);
            }
            out
        })
    }

    /// 通知 Rust 侧某声道非循环音频播放完毕。
    #[func]
    fn notify_audio_finished(&mut self, channel: i32) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                sess.vm.notify_audio_finished(channel.max(0) as usize);
            }
        });
    }

    /// 供自动化测试校验 7 角色语音增益折算（0 档禁播返回 `Variant::nil()`）。
    #[func]
    fn eval_voice_gain_db(&mut self, master_vol: i32, char_vol: i32) -> Variant {
        self.guarded(Variant::nil(), |_| {
            match effective_voice_gain_db(master_vol, char_vol) {
                Some(db) => (db as f64).to_variant(),
                None => Variant::nil(),
            }
        })
    }

    /// 读取生效的 `common_int[idx]`（自动叠合一键全 CG / 全回想解锁视图）。
    #[func]
    fn get_effective_common_int(&mut self, idx: i32) -> i32 {
        self.guarded(0, |this| {
            this.session
                .as_ref()
                .map(|s| s.vm.read_common_int_effective(idx.max(0) as usize))
                .unwrap_or(0)
        })
    }

    /// 读取底层原始 `common_int[idx]`（不受全解锁视图开关覆盖）。
    #[func]
    fn get_common_int_raw(&mut self, idx: i32) -> i32 {
        self.guarded(0, |this| {
            this.session
                .as_ref()
                .and_then(|s| s.vm.memory.common_int.get(idx.max(0) as usize).copied())
                .unwrap_or(0)
        })
    }

    /// 主动持久化全局配置至独立 JSON（用于切后台挂起或退出前安全落盘）。
    #[func]
    fn persist_global_json(&mut self) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_ref() else {
                return false;
            };
            match sess.vm.persist_global_json() {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("全局 JSON 落盘失败: {e}"));
                    false
                }
            }
        })
    }

    /// 主动对 2.52 GiB 双归档 `mmap` 调用 `madvise(MADV_DONTNEED)` 归还物理页（iOS 退后台/低内存防 Jetsam）。
    #[func]
    fn advise_mmap_dontneed(&mut self) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_ref() else {
                return false;
            };
            sess.vfs.advise_dontneed();
            true
        })
    }

    /// 响应系统内存警告 (`NOTIFICATION_OS_MEMORY_WARNING`)，将纹理 LRU 裁剪至安全水位并归还 mmap 物理页；
    /// 若 `target_max_bytes == 0` 同步清空 SE 缓存，返回裁剪后的纹理缓存字节数。
    #[func]
    fn trim_texture_cache(&mut self, target_max_bytes: i64) -> i64 {
        self.guarded(0, |this| {
            let Some(sess) = this.session.as_mut() else {
                return 0;
            };
            let target = target_max_bytes.max(0) as usize;
            let remaining = sess.texture_cache.trim_to_bytes(target);
            if target == 0 {
                sess.se_cache.clear();
            }
            sess.vfs.advise_dontneed();
            remaining as i64
        })
    }

    /// 获取指定图层当前绑定的独立遮罩名（用于验证 `COM[20]` 消息框透明度 `_MainMsgMask9..0` 联动）。
    #[func]
    fn get_layer_mask_name(&mut self, rclick_stage: bool, layer_idx: i32) -> GString {
        self.guarded(GString::new(), |this| {
            let Some(sess) = this.session.as_ref() else {
                return GString::new();
            };
            let ctx = if rclick_stage {
                &sess.vm.stage.rclick_stage
            } else {
                &sess.vm.stage.main_stage
            };
            let Some(layer) = ctx.layers.get(layer_idx.max(0) as usize) else {
                return GString::new();
            };
            if layer.mask_slot < 0 {
                return GString::new();
            }
            let name = ctx
                .masks
                .get(layer.mask_slot as usize)
                .and_then(|m| m.image_name.as_deref())
                .unwrap_or("");
            GString::from(name)
        })
    }

    /// 获取指定消息窗口当前的逐字间隔（ms，用于验证文字速度 10 档真生效）。
    #[func]
    fn get_msg_window_speed(&mut self, win_id: i32) -> i32 {
        self.guarded(-1, |this| {
            this.session
                .as_ref()
                .and_then(|s| s.vm.stage.msg_windows.get(win_id.max(0) as usize))
                .map(|w| w.speed_ms)
                .unwrap_or(-1)
        })
    }

    /// 导出 11 声道实时音频状态（含 Bus、音量 dB、播放态、循环态与绑定的 COM 索引）。
    #[func]
    fn get_audio_channels_state(&mut self) -> Array<Dictionary> {
        self.guarded(Array::new(), |this| {
            let mut out = Array::new();
            let Some(sess) = this.session.as_ref() else {
                return out;
            };
            for ch in &sess.vm.stage.audio_channels {
                let mut d = Dictionary::new();
                d.set("channel", ch.channel_id as i64);
                d.set("bus", bus_name(ch.bus));
                d.set("sound_name", ch.sound_name.as_deref().unwrap_or(""));
                d.set("playing", ch.playing);
                d.set("looping", ch.looping);
                d.set("current_db", ch.current_db as f64);
                d.set("current_pan", ch.current_pan as f64);
                out.push(&d);
            }
            out
        })
    }

    /// 导出当前活跃 `ClickableMap` 中静态已选中/锁定高亮项（`enabled == false && w > 0 && h > 0`），
    /// 导出当前活跃 `ClickableMap` 或 `SaveLoadMap` 的全部底图切块项（严格对齐 `lcsebody.exe` `0x43d780`）。
    /// - `item.sx < 0`：纯隐形热区，不绘制；
    /// - `item.enabled == false`（state 0）：取 `sx`（禁用态或设置页当前选中亮灯态）；
    /// - `item.enabled == true`（state 1）：取 `sx + w`（正常可点击常态）。
    #[func]
    fn get_clickable_static_items(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            let mut arr = Array::<Dictionary>::new();
            d.set("active", false);
            d.set("items", arr.clone());
            let Some(sess) = this.session.as_ref() else {
                return d;
            };
            let ctx = sess.vm.stage.active_stage();
            let resolve_chip = |chip_layer: i32| -> (&str, &str) {
                if chip_layer < 0 {
                    return ("", "");
                }
                let layer_opt = ctx
                    .layers
                    .get(chip_layer as usize)
                    .or_else(|| sess.vm.stage.main_stage.layers.get(chip_layer as usize));
                let Some(l) = layer_opt else {
                    return ("", "");
                };
                let img = l.image_name.as_deref().unwrap_or("");
                let mask = if l.mask_slot >= 0 {
                    ctx.masks
                        .get(l.mask_slot as usize)
                        .or_else(|| sess.vm.stage.main_stage.masks.get(l.mask_slot as usize))
                        .and_then(|m| m.image_name.as_deref())
                        .unwrap_or("")
                } else {
                    ""
                };
                (img, mask)
            };

            let (img, mask) = if let Some(map) = &ctx.clickable_map {
                let (img, mask) = resolve_chip(map.chip_layer);
                if !img.is_empty() {
                    for (idx, item) in map.items.iter().enumerate() {
                        if item.sx >= 0 && item.sy >= 0 && item.w > 0 && item.h > 0 {
                            let draw_sx = if item.enabled {
                                item.sx + item.w
                            } else {
                                item.sx
                            };
                            let mut it = Dictionary::new();
                            it.set("index", idx as i64);
                            it.set("x", item.x);
                            it.set("y", item.y);
                            it.set("sx", draw_sx);
                            it.set("sy", item.sy);
                            it.set("w", item.w);
                            it.set("h", item.h);
                            arr.push(&it);
                        }
                    }
                }
                (img, mask)
            } else if let Some(map) = &ctx.save_load_map {
                let (img, mask) = resolve_chip(map.chip_layer);
                if !img.is_empty() {
                    for (idx, item) in map.items.iter().enumerate() {
                        // 对齐 lcsebody.exe 0x469c48：存档槽 (is_slot==true) 绝不切 _sl_chip
                        if item.is_slot {
                            continue;
                        }
                        if item.sx >= 0 && item.sy >= 0 && item.w > 0 && item.h > 0 {
                            let draw_sx = if item.enabled {
                                item.sx + item.w
                            } else {
                                item.sx
                            };
                            let mut it = Dictionary::new();
                            it.set("index", idx as i64);
                            it.set("x", item.x);
                            it.set("y", item.y);
                            it.set("sx", draw_sx);
                            it.set("sy", item.sy);
                            it.set("w", item.w);
                            it.set("h", item.h);
                            arr.push(&it);
                        }
                    }
                }
                (img, mask)
            } else {
                return d;
            };

            d.set("active", !arr.is_empty());
            d.set("image_name", img);
            d.set("mask_name", mask);
            d.set("items", arr);
            d
        })
    }

    /// 供自动化测试压栈调用指定内嵌子脚本（如 `_CAMSHOTCOUNTDOWN`）。
    #[func]
    fn call_script_for_verify(&mut self, script_name: GString) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            match sess.vm.call_script_sub(&script_name.to_string()) {
                Ok(()) => true,
                Err(e) => {
                    this.record_err(format!("调用子脚本失败: {e}"));
                    false
                }
            }
        })
    }

    /// 供自动化测试读写局部整数变量 `vars_int[idx]`（如 `_CAMSHOTCOUNTDOWN` 计数器 `I[365]`）。
    #[func]
    fn set_var_int_for_verify(&mut self, idx: i32, val: i32) {
        self.guarded((), |this| {
            if let Some(sess) = this.session.as_mut() {
                if let Some(slot) = sess.vm.memory.vars_int.get_mut(idx.max(0) as usize) {
                    *slot = val;
                }
            }
        });
    }

    #[func]
    fn get_var_int_for_verify(&mut self, idx: i32) -> i32 {
        self.guarded(0, |this| {
            this.session
                .as_ref()
                .and_then(|s| s.vm.memory.vars_int.get(idx.max(0) as usize).copied())
                .unwrap_or(0)
        })
    }

    /// 触发指定角色语音试听测试（供验证 7 角色 0 档真禁播与非 0 档增益折算）。
    #[func]
    fn trigger_voice_for_verify(&mut self, voice_name: GString, char_com_idx: i32) -> bool {
        self.guarded(false, |this| {
            let Some(sess) = this.session.as_mut() else {
                return false;
            };
            let idx_opt = if char_com_idx >= 0 {
                Some(char_com_idx as usize)
            } else {
                None
            };
            sess.vm.stage.trigger_voice_playback(
                3,
                &voice_name.to_string(),
                idx_opt,
                &sess.vm.memory.common_int,
            )
        })
    }

    /// 获取当前进程内存占用字节数（返回私有独占提交内存 `private_bytes`，排除可丢弃的只读 mmap 文件页）。
    #[func]
    fn get_process_rss_bytes(&mut self) -> i64 {
        self.guarded(0, |this| {
            let (private_b, _ws_b) = query_os_process_mem_bytes();
            if private_b > 0 {
                return private_b as i64;
            }
            this.session
                .as_ref()
                .map(|s| (s.texture_cache.current_bytes() + s.se_cache.current_bytes()) as i64)
                .unwrap_or(0)
        })
    }

    /// 获取详细进程内存统计（`private_bytes` 私有独占内存 + `working_set_bytes` 含只读 mmap 工作集）。
    #[func]
    fn get_process_memory_info(&mut self) -> Dictionary {
        self.guarded(Dictionary::new(), |this| {
            let mut d = Dictionary::new();
            let (private_b, ws_b) = query_os_process_mem_bytes();
            let tex_b = this
                .session
                .as_ref()
                .map(|s| s.texture_cache.current_bytes())
                .unwrap_or(0);
            let se_b = this
                .session
                .as_ref()
                .map(|s| s.se_cache.current_bytes())
                .unwrap_or(0);
            d.set("private_bytes", private_b as i64);
            d.set("working_set_bytes", ws_b as i64);
            d.set("texture_cache_bytes", tex_b as i64);
            d.set("se_cache_bytes", se_b as i64);
            d
        })
    }
}

#[cfg(target_os = "windows")]
fn query_os_process_mem_bytes() -> (usize, usize) {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    unsafe {
        let ok = K32GetProcessMemoryInfo(GetCurrentProcess(), pmc.as_mut_ptr(), cb);
        if ok != 0 {
            let v = pmc.assume_init();
            (v.pagefile_usage, v.working_set_size)
        } else {
            (0, 0)
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn query_os_process_mem_bytes() -> (usize, usize) {
    (0, 0)
}

fn yield_kind_name(y: &VmYield) -> &'static str {
    match y {
        VmYield::Running => "running",
        VmYield::WaitTimer { .. } => "wait_timer",
        VmYield::WaitClickOrTime { .. } => "wait_click_or_time",
        VmYield::GraphicEffect { .. } => "graphic_effect",
        VmYield::Message(_) => "message",
        VmYield::HideMessageBox => "hide_message_box",
        VmYield::WaitClickableMap(_) => "wait_clickable_map",
        VmYield::WaitSaveLoadMap(_) => "wait_saveload_map",
        VmYield::BacklogModal => "backlog_modal",
        VmYield::MsgBox(_) => "msgbox",
        VmYield::Halted => "halted",
    }
}

fn bus_name(bus: AudioBus) -> &'static str {
    match bus {
        AudioBus::Bgm => "BGM",
        AudioBus::Env => "Env",
        AudioBus::Se => "SE",
        AudioBus::Voice => "Voice",
    }
}

fn vm_event_to_dict(ev: VmEvent) -> Dictionary {
    let mut d = Dictionary::new();
    match ev {
        VmEvent::WindowTitleChanged(title) => {
            d.set("type", "window_title");
            d.set("title", title.as_str());
        }
        VmEvent::GraphicEffect(kind) => {
            d.set("type", "graphic_effect");
            match kind {
                GraphicEffectKind::ImmediateFlush => {
                    d.set("mode", "immediate");
                    d.set("speed", 255);
                    d.set("mask_layer", -1);
                }
                GraphicEffectKind::Crossfade { speed, wait_flag } => {
                    d.set("mode", "crossfade");
                    d.set("speed", speed);
                    d.set("wait_flag", wait_flag);
                    d.set("mask_layer", -1);
                }
                GraphicEffectKind::RuleMaskFade {
                    speed,
                    mask_layer,
                    wait_flag,
                } => {
                    d.set("mode", "rule_mask");
                    d.set("speed", speed);
                    d.set("wait_flag", wait_flag);
                    d.set("mask_layer", mask_layer as i64);
                }
            }
        }
        VmEvent::PlayAudio {
            channel,
            bus,
            name,
            looping,
            external_stream,
            volume_db,
            pan,
        } => {
            d.set("type", "play_audio");
            d.set("channel", channel as i64);
            d.set("bus", bus_name(bus));
            d.set("name", name.as_str());
            d.set("looping", looping);
            d.set("external_stream", external_stream);
            d.set("volume_db", volume_db as f64);
            d.set("pan", pan as f64);
        }
        VmEvent::StopAudio { channel } => {
            d.set("type", "stop_audio");
            d.set("channel", channel as i64);
        }
        VmEvent::FadeOutAudio {
            channel,
            duration_ms,
        } => {
            d.set("type", "fade_out_audio");
            d.set("channel", channel as i64);
            d.set("duration_ms", duration_ms as i64);
        }
        VmEvent::UpdateAudioVolume { channel, volume_db } => {
            d.set("type", "update_audio_volume");
            d.set("channel", channel as i64);
            d.set("volume_db", volume_db as f64);
        }
        VmEvent::UpdateAudioPan { channel, pan } => {
            d.set("type", "update_audio_pan");
            d.set("channel", channel as i64);
            d.set("pan", pan as f64);
        }
        VmEvent::VoiceSuppressedByZeroVolume {
            voice_name,
            char_com_idx,
        } => {
            d.set("type", "voice_suppressed");
            d.set("voice_name", voice_name.as_str());
            d.set(
                "char_com_idx",
                char_com_idx.map(|v| v as i64).unwrap_or(-1),
            );
        }
        VmEvent::ShowCutIn { layer, shown } => {
            d.set("type", "show_cut_in");
            d.set("layer", layer as i64);
            d.set("shown", shown);
        }
        VmEvent::DisplayModeChanged(mode) => {
            d.set("type", "display_mode_changed");
            d.set("mode", mode.to_com3());
        }
        VmEvent::MsgBoxRequested {
            title,
            text,
            msg_type,
        } => {
            d.set("type", "msgbox_requested");
            d.set("title", title.as_str());
            d.set("text", text.as_str());
            d.set("msg_type", msg_type);
        }
        VmEvent::StartupFullscreenPromptSuppressed => {
            d.set("type", "startup_prompt_suppressed");
        }
        VmEvent::OpenExternal { target, wait } => {
            d.set("type", "open_external");
            d.set("target", target.as_str());
            d.set("wait", wait);
        }
        VmEvent::ReturnedToTitle => {
            d.set("type", "returned_to_title");
        }
        VmEvent::ExitRedirectedToTitle => {
            d.set("type", "exit_redirected_to_title");
        }
        VmEvent::SaveCompleted { slot_index } => {
            d.set("type", "save_completed");
            d.set("slot_index", slot_index as i64);
        }
        VmEvent::LoadCompleted { slot_index } => {
            d.set("type", "load_completed");
            d.set("slot_index", slot_index as i64);
        }
    }
    d
}
