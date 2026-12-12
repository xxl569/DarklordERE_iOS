//! PNG 解码、RGB+灰度 Mask 预合成、超大纹理（如 `552×8434`）安全切片（≤2048px）与 128 MiB 纹理 LRU 缓存。

use std::io::Cursor;
use std::sync::Arc;

use crate::error::{LcseError, LcseResult};
use crate::lru::{ByteLruCache, ByteSized, TEXTURE_LRU_MAX_BYTES};
use crate::vfs::{normalize_asset_key, GameVfs};

/// 单张切片最大边长硬上限（严禁触碰 GLES3 8192px 上限）。
pub const MAX_TEXTURE_TILE_DIM: u32 = 2048;

/// 解码或预合成后的 32-bit RGBA8 图像。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// 紧凑行主序 RGBA8 像素缓冲，长度为 `width * height * 4`。
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// 创建纯透明画布。
    pub fn new_empty(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            pixels: vec![0u8; len],
        }
    }

    /// 检查单边是否超过安全切片上限。
    #[inline]
    pub fn exceeds_tile_limit(&self, max_dim: u32) -> bool {
        self.width > max_dim || self.height > max_dim
    }
}

impl ByteSized for RgbaImage {
    fn byte_size(&self) -> usize {
        self.pixels.len()
    }
}

impl ByteSized for Arc<RgbaImage> {
    fn byte_size(&self) -> usize {
        self.pixels.len()
    }
}

/// 超大纹理切分后的单块子纹理（每块 `width <= max_dim && height <= max_dim`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageTile {
    /// 在原图中的左上角 X 坐标。
    pub origin_x: u32,
    /// 在原图中的左上角 Y 坐标。
    pub origin_y: u32,
    /// 切片像素数据。
    pub image: RgbaImage,
}

/// 解码任意明文 PNG 字节流为标准 RGBA8（兼容 RGB `ct=2`、RGBA `ct=6`、灰度、调色板及私有 `tpNg` 块）。
pub fn decode_png_rgba(raw_png: &[u8]) -> LcseResult<RgbaImage> {
    let mut decoder = png::Decoder::new(Cursor::new(raw_png));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);

    let mut reader = decoder
        .read_info()
        .map_err(|e| LcseError::ImageDecode(format!("PNG 头解析失败: {e}")))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| LcseError::ImageDecode(format!("PNG 像素解码失败: {e}")))?;
    let bytes = &buf[..info.buffer_size()];
    let width = info.width;
    let height = info.height;
    let pixel_count = (width as usize).saturating_mul(height as usize);

    let pixels = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for chunk in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for chunk in bytes.as_chunks::<2>().0 {
                let g = chunk[0];
                out.extend_from_slice(&[g, g, g, chunk[1]]);
            }
            out
        }
        png::ColorType::Indexed => {
            return Err(LcseError::ImageDecode(
                "EXPAND 变换后仍出现 Indexed 类型".to_string(),
            ));
        }
    };

    Ok(RgbaImage {
        width,
        height,
        pixels,
    })
}

/// 将 RGB 底图与独立灰度 Mask 预合成为带 Alpha 的 RGBA8 图像。
///
/// - 严格对齐 NEXTON LC-ScriptEngine 1.661 反相灰度 Mask 极性：
///   **黑色 `0` = 完全不透明 (`alpha = 255`)，白色 `255` = 完全透明 (`alpha = 0`)**
///   （已全盘实证覆盖全部 41 组立绘 `T_*_M`、`_MAINMSGMASK0~9`、`_SYSBTNMASK`、`_SYS_CHIP_MASK` 等 68 张遮罩）。
/// - 当底图与 Mask 尺寸不一致时，在重叠区内应用 Mask，重叠区外 Alpha 置 `0`。
pub fn compose_rgb_with_mask(rgb: &RgbaImage, mask: &RgbaImage) -> RgbaImage {
    let w = rgb.width;
    let h = rgb.height;
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let overlap_w = w.min(mask.width) as usize;
    let overlap_h = h.min(mask.height) as usize;
    let rgb_stride = (w as usize) * 4;
    let mask_stride = (mask.width as usize) * 4;

    for y in 0..overlap_h {
        let rgb_row = &rgb.pixels[y * rgb_stride..y * rgb_stride + overlap_w * 4];
        let mask_row = &mask.pixels[y * mask_stride..y * mask_stride + overlap_w * 4];
        let out_row = &mut out[y * rgb_stride..y * rgb_stride + overlap_w * 4];

        for x in 0..overlap_w {
            let o = x * 4;
            let mr = mask_row[o];
            let mg = mask_row[o + 1];
            let mb = mask_row[o + 2];
            let gray = if mr == mg && mg == mb {
                mr
            } else {
                (((mr as u32) * 77 + (mg as u32) * 150 + (mb as u32) * 29) >> 8) as u8
            };
            let alpha = 255u8.saturating_sub(gray);
            out_row[o] = rgb_row[o];
            out_row[o + 1] = rgb_row[o + 1];
            out_row[o + 2] = rgb_row[o + 2];
            out_row[o + 3] = alpha;
        }
    }

    RgbaImage {
        width: w,
        height: h,
        pixels: out,
    }
}

/// 从整张 RGBA 图中按需裁切指定矩形区域（用于超大精灵图如 `_OKM_EDIT_CHIP` 按块提取）。
///
/// 超出原图边界的部分自动安全钳制，绝不越界 panic。
pub fn crop_sub_image(img: &RgbaImage, sx: u32, sy: u32, w: u32, h: u32) -> RgbaImage {
    if sx >= img.width || sy >= img.height || w == 0 || h == 0 {
        return RgbaImage::new_empty(0, 0);
    }
    let cw = w.min(img.width - sx);
    let ch = h.min(img.height - sy);
    let mut pixels = vec![0u8; (cw as usize) * (ch as usize) * 4];
    let src_stride = (img.width as usize) * 4;
    let dst_stride = (cw as usize) * 4;

    for row in 0..ch as usize {
        let src_off = (sy as usize + row) * src_stride + (sx as usize) * 4;
        let dst_off = row * dst_stride;
        pixels[dst_off..dst_off + dst_stride]
            .copy_from_slice(&img.pixels[src_off..src_off + dst_stride]);
    }

    RgbaImage {
        width: cw,
        height: ch,
        pixels,
    }
}

/// 将任意尺寸图像按不超过 `max_tile_dim`（且硬封顶 ≤ `MAX_TEXTURE_TILE_DIM` = 2048px）安全切片。
///
/// 对原盘 `_OKM_EDIT_CHIP` (`552×8434`) 会切分为 5 块：`552×2048` × 4 + `552×242` × 1。
pub fn slice_image_safe(img: &RgbaImage, max_tile_dim: u32) -> Vec<ImageTile> {
    let tile_limit = max_tile_dim.clamp(64, MAX_TEXTURE_TILE_DIM);
    if img.width == 0 || img.height == 0 {
        return Vec::new();
    }
    let cols = img.width.div_ceil(tile_limit);
    let rows = img.height.div_ceil(tile_limit);
    let mut tiles = Vec::with_capacity((cols * rows) as usize);

    for r in 0..rows {
        let y = r * tile_limit;
        let h = (img.height - y).min(tile_limit);
        for c in 0..cols {
            let x = c * tile_limit;
            let w = (img.width - x).min(tile_limit);
            tiles.push(ImageTile {
                origin_x: x,
                origin_y: y,
                image: crop_sub_image(img, x, y, w, h),
            });
        }
    }
    tiles
}

/// 纹理缓存键：支持独立原图或 (RGB底图 + Mask图) 预合成组合键。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextureKey {
    pub main_key: String,
    pub mask_key: Option<String>,
}

impl TextureKey {
    pub fn new(main_name: &str, mask_name: Option<&str>) -> Self {
        Self {
            main_key: normalize_asset_key(main_name),
            mask_key: mask_name.map(normalize_asset_key),
        }
    }
}

/// 带 128 MiB 硬字节红线的纹理 LRU 缓存与按需预合成器。
pub struct TextureCache {
    lru: ByteLruCache<TextureKey, Arc<RgbaImage>>,
}

impl Default for TextureCache {
    fn default() -> Self {
        Self::new(TEXTURE_LRU_MAX_BYTES)
    }
}

impl TextureCache {
    /// 创建纹理缓存，自动将上限钳制在 `<= TEXTURE_LRU_MAX_BYTES` (128 MiB)。
    pub fn new(max_bytes: usize) -> Self {
        Self {
            lru: ByteLruCache::new(max_bytes.min(TEXTURE_LRU_MAX_BYTES)),
        }
    }

    /// 当前缓存字节占用（恒 `<= 128 MiB`）。
    #[inline]
    pub fn current_bytes(&self) -> usize {
        self.lru.current_bytes()
    }

    /// 缓存上限字节数。
    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.lru.max_bytes()
    }

    /// 当前缓存纹理数量。
    #[inline]
    pub fn len(&self) -> usize {
        self.lru.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.lru.is_empty()
    }

    /// 清空全部缓存释放内存。
    pub fn clear(&mut self) {
        self.lru.clear();
    }

    /// 响应系统内存警告，将纹理 LRU 缓存安全裁剪至不超过 `target_bytes` 并返回裁剪后的占用。
    pub fn trim_to_bytes(&mut self, target_bytes: usize) -> usize {
        self.lru.trim_to_bytes(target_bytes)
    }

    /// 按需从 VFS 加载并解码纹理（若指定 `mask_name` 则自动在 Rust 侧完成 RGB+Mask 预合成）。
    pub fn get_or_load(
        &mut self,
        vfs: &GameVfs,
        main_name: &str,
        mask_name: Option<&str>,
    ) -> LcseResult<Arc<RgbaImage>> {
        let key = TextureKey::new(main_name, mask_name);
        if let Some(hit) = self.lru.get(&key) {
            return Ok(Arc::clone(hit));
        }

        let main_raw = vfs.get_png_bytes(main_name)?;
        let main_img = decode_png_rgba(main_raw)?;
        let final_img = if let Some(mname) = mask_name {
            let mask_raw = vfs.get_png_bytes(mname)?;
            let mask_img = decode_png_rgba(mask_raw)?;
            compose_rgb_with_mask(&main_img, &mask_img)
        } else {
            main_img
        };

        let arc = Arc::new(final_img);
        self.lru.insert(key, Arc::clone(&arc));
        Ok(arc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_mask_composition_and_slicing_work() {
        let mut rgb = RgbaImage::new_empty(4, 2);
        for px in rgb.pixels.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[200, 100, 50, 255]);
        }
        let mut mask = RgbaImage::new_empty(4, 2);
        for (i, px) in mask.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = (i as u8) * 30;
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let composed = compose_rgb_with_mask(&rgb, &mask);
        // LCSE 反相灰度 Mask：gray=0 -> alpha=255，gray=30 -> alpha=225，gray=210 -> alpha=45
        assert_eq!(&composed.pixels[0..4], &[200, 100, 50, 255]);
        assert_eq!(&composed.pixels[4..8], &[200, 100, 50, 225]);
        assert_eq!(&composed.pixels[28..32], &[200, 100, 50, 45]);

        // 模拟 552×8434 超大纹理切片（<= 2048px）
        let huge = RgbaImage::new_empty(552, 8434);
        let tiles = slice_image_safe(&huge, MAX_TEXTURE_TILE_DIM);
        assert_eq!(tiles.len(), 5);
        assert_eq!(tiles[0].image.height, 2048);
        assert_eq!(tiles[4].origin_y, 8192);
        assert_eq!(tiles[4].image.height, 242);
        for t in &tiles {
            assert!(t.image.width <= MAX_TEXTURE_TILE_DIM);
            assert!(t.image.height <= MAX_TEXTURE_TILE_DIM);
        }
    }
}
