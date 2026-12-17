//! 有界图片解码（防解压炸弹与 EXIF 方向校正）、缩略图画布合成与单元格比例尺寸计算。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, ensure};
use base64::Engine;
use image::{DynamicImage, ImageDecoder, ImageReader, Rgb, RgbImage};

use super::cache::{SplitPreviewCache, cached_local_file_stat};

/// 输入框缩略图卡片占用的固定列数与行数（与 SAI `composer_tile` 一致）。
pub const COMPOSER_TILE_COLS: usize = 6;
pub const COMPOSER_TILE_ROWS: usize = 3;
pub const COMPOSER_TILE_GAP: usize = 1;

const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 16384;
const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TILE_SIDE: usize = 512;
const DIM_POS_CACHE_MAX: usize = 1024;
const DIM_NEG_CACHE_MAX: usize = 2048;

/// 可预览图片来源：支持本地文件路径或内存 Base64 图像数据（`Arc<str>` 零拷贝共享）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    LocalPath(PathBuf),
    Base64 {
        mime_type: String,
        data: Arc<str>,
        path: Option<PathBuf>,
    },
}

impl ImageSource {
    /// 计算用于渲染缓存的稳定内容哈希（本地文件结合文件大小与修改时间，更新后自动失效）。
    pub fn cache_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        match self {
            Self::LocalPath(p) => {
                0u8.hash(&mut h);
                p.hash(&mut h);
                if let Some(meta) = cached_local_file_stat(p) {
                    meta.len.hash(&mut h);
                    meta.modified.hash(&mut h);
                }
            }
            Self::Base64 {
                mime_type,
                data,
                path,
            } => {
                1u8.hash(&mut h);
                mime_type.hash(&mut h);
                data.len().hash(&mut h);
                // 仅哈希头尾各 512 字节 + 长度，毫秒级区分大 Base64 图
                let head_end = data.len().min(512);
                data.as_bytes()[..head_end].hash(&mut h);
                if data.len() > 512 {
                    data.as_bytes()[data.len() - 512..].hash(&mut h);
                }
                path.hash(&mut h);
            }
        }
        h.finish()
    }

    /// 返回关联的本地路径（若存在），供点击直接用系统看图器打开。
    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::LocalPath(p) => Some(p.as_path()),
            Self::Base64 { path, .. } => path.as_deref(),
        }
    }

    /// 返回简短可读格式标签（如 `PNG`、`JPEG`、`WEBP`）。
    pub fn format_badge(&self) -> &'static str {
        match self {
            Self::Base64 { mime_type, .. } => mime_to_badge(mime_type),
            Self::LocalPath(p) => p
                .extension()
                .and_then(|e| e.to_str())
                .map(ext_to_badge)
                .unwrap_or("IMG"),
        }
    }
}

/// 判断给定文件路径扩展名是否为支持预览的图片格式（含栅格图与 SVG 矢量图）。
///
/// 参数:
/// - `path`: 本地文件路径或文件名
///
/// 返回:
/// - 为 `.png`/`.jpg`/`.jpeg`/`.gif`/`.webp`/`.bmp`/`.svg` 时返回 `true`
pub fn is_supported_image_path(path: &str) -> bool {
    let ext = Path::new(path.trim())
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg"
    )
}

fn mime_to_badge(mime: &str) -> &'static str {
    let lower = mime.trim().to_ascii_lowercase();
    if lower.contains("png") {
        "PNG"
    } else if lower.contains("jpeg") || lower.contains("jpg") {
        "JPEG"
    } else if lower.contains("webp") {
        "WEBP"
    } else if lower.contains("gif") {
        "GIF"
    } else if lower.contains("bmp") {
        "BMP"
    } else if lower.contains("svg") {
        "SVG"
    } else {
        "IMG"
    }
}

fn ext_to_badge(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "png" => "PNG",
        "jpg" | "jpeg" => "JPEG",
        "webp" => "WEBP",
        "gif" => "GIF",
        "bmp" => "BMP",
        "svg" => "SVG",
        _ => "IMG",
    }
}

fn is_svg_source(source: &ImageSource) -> bool {
    match source {
        ImageSource::LocalPath(p) => p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("svg")),
        ImageSource::Base64 {
            mime_type, path, ..
        } => {
            mime_type.to_ascii_lowercase().contains("svg")
                || path
                    .as_deref()
                    .and_then(|p| p.extension())
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
        }
    }
}

/// 读取有界图片原始字节（上限 16 MiB）。
fn read_source_bytes(source: &ImageSource) -> Result<Vec<u8>> {
    match source {
        ImageSource::LocalPath(path) => {
            let meta = std::fs::metadata(path)
                .with_context(|| format!("inspect image {}", path.display()))?;
            ensure!(meta.is_file(), "image path is not a regular file");
            ensure!(
                meta.len() <= MAX_SOURCE_BYTES as u64,
                "image file too large"
            );
            let file = std::fs::File::open(path)
                .with_context(|| format!("open image {}", path.display()))?;
            let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_SOURCE_BYTES));
            file.take(MAX_SOURCE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(!bytes.is_empty(), "empty image file");
            ensure!(bytes.len() <= MAX_SOURCE_BYTES, "image file exceeds limit");
            Ok(bytes)
        }
        ImageSource::Base64 { data, .. } => {
            let encoded_limit = MAX_SOURCE_BYTES.div_ceil(3) * 4 + 16;
            ensure!(
                data.len() <= encoded_limit,
                "base64 image exceeds size limit"
            );
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .context("decode base64 image")?;
            ensure!(!bytes.is_empty(), "empty base64 image");
            ensure!(
                bytes.len() <= MAX_SOURCE_BYTES,
                "decoded image exceeds limit"
            );
            Ok(bytes)
        }
    }
}

/// 仅读取图片头部像素尺寸（正/负分离有界 LRU 缓存，避免 30 FPS 帧循环重复解码或被超限图冲刷）。
///
/// 参数:
/// - `source`: 图片来源
///
/// 返回:
/// - 成功返回 `Some((width, height))`
pub fn probe_dimensions(source: &ImageSource) -> Option<(u32, u32)> {
    probe_dimensions_with_key(source, source.cache_key())
}

/// 复用已计算 `source_key` 的图片尺寸探测接口（避免单帧内重复调用 `cache_key`）。
///
/// 参数:
/// - `source`: 图片来源
/// - `source_key`: 预先计算的 `source.cache_key()`
///
/// 返回:
/// - 成功返回 `Some((width, height))`
pub fn probe_dimensions_with_key(source: &ImageSource, source_key: u64) -> Option<(u32, u32)> {
    static DIM_CACHE: OnceLock<Mutex<SplitPreviewCache<(u32, u32)>>> = OnceLock::new();
    let cache = DIM_CACHE
        .get_or_init(|| Mutex::new(SplitPreviewCache::new(DIM_POS_CACHE_MAX, DIM_NEG_CACHE_MAX)));

    if let Ok(mut guard) = cache.lock()
        && let Some(hit) = guard.get(source_key)
    {
        return hit;
    }

    let computed = probe_dimensions_uncached(source);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(source_key, computed);
    }
    computed
}

fn probe_dimensions_uncached(source: &ImageSource) -> Option<(u32, u32)> {
    if is_svg_source(source) {
        let bytes = read_source_bytes(source).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        return crate::rich_media::svg::probe_svg_dimensions(text);
    }
    match source {
        ImageSource::LocalPath(path) => {
            let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
            reader.into_dimensions().ok()
        }
        ImageSource::Base64 { .. } => {
            let bytes = read_source_bytes(source).ok()?;
            let reader = ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .ok()?;
            reader.into_dimensions().ok()
        }
    }
}

/// 有界安全解码图片并应用 EXIF 方向校正（原生支持 SVG 矢量图光栅化）。
///
/// 参数:
/// - `source`: 图片来源
///
/// 返回:
/// - 解码并校正方向后的 `DynamicImage`
pub fn decode_image(source: &ImageSource) -> Result<DynamicImage> {
    let bytes = read_source_bytes(source)?;
    if is_svg_source(source) {
        let text = std::str::from_utf8(&bytes).context("svg is not valid utf-8")?;
        return crate::rich_media::svg::rasterize_svg_to_dynamic_image(text);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);

    let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    reader.limits(limits.clone());
    let mut decoder = reader
        .into_decoder()
        .context("open bounded image decoder")?;
    let (w, h) = decoder.dimensions();
    ensure!(w > 0 && h > 0, "empty image dimensions");
    ensure!(
        u64::from(w) * u64::from(h) <= MAX_IMAGE_PIXELS,
        "image pixel count exceeds limit"
    );
    limits
        .reserve(decoder.total_bytes())
        .context("image decoded memory exceeds limit")?;
    decoder.set_limits(limits)?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).context("decode image pixels")?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// 合成输入框 `6x3` 居中带细边框的不透明缩略图画布（复刻 SAI `composer_tile` 风格）。
///
/// 参数:
/// - `img`: 已解码的原图
/// - `cell_px`: 终端单元格像素宽高
/// - `bg_rgb`: 画布底色 RGB
/// - `border_rgb`: 1px 细边框 RGB
///
/// 返回:
/// - 合成后的 `RgbImage`
pub fn compose_composer_tile(
    img: &DynamicImage,
    cell_px: (usize, usize),
    bg_rgb: [u8; 3],
    border_rgb: [u8; 3],
) -> RgbImage {
    let width = (cell_px.0.saturating_mul(COMPOSER_TILE_COLS)).clamp(12, MAX_TILE_SIDE) as u32;
    let height = (cell_px.1.saturating_mul(COMPOSER_TILE_ROWS)).clamp(12, MAX_TILE_SIDE) as u32;
    let thumb = img
        .thumbnail(
            width.saturating_sub(2).max(1),
            height.saturating_sub(2).max(1),
        )
        .to_rgba8();
    let bg = Rgb(bg_rgb);
    let border = Rgb(border_rgb);
    let mut canvas = RgbImage::from_pixel(width, height, bg);
    let left = (width.saturating_sub(thumb.width())) / 2;
    let top = (height.saturating_sub(thumb.height())) / 2;

    // 1. Alpha 混合透明像素至画布底色，避免 PNG 透明区域发黑或失真
    for (x, y, px) in thumb.enumerate_pixels() {
        let a = u32::from(px[3]);
        let inv = 255 - a;
        let blended = [
            ((u32::from(px[0]) * a + u32::from(bg_rgb[0]) * inv + 127) / 255) as u8,
            ((u32::from(px[1]) * a + u32::from(bg_rgb[1]) * inv + 127) / 255) as u8,
            ((u32::from(px[2]) * a + u32::from(bg_rgb[2]) * inv + 127) / 255) as u8,
        ];
        if left + x < width && top + y < height {
            canvas.put_pixel(left + x, top + y, Rgb(blended));
        }
    }
    // 2. 绘制 1px 细腻外框，使深浅图片在任意主题底色下轮廓清晰
    for x in 0..width {
        canvas.put_pixel(x, 0, border);
        canvas.put_pixel(x, height - 1, border);
    }
    for y in 0..height {
        canvas.put_pixel(0, y, border);
        canvas.put_pixel(width - 1, y, border);
    }
    canvas
}

/// 按图片纵横比与终端单元格像素尺寸，计算严格落在 `(max_cols, max_rows)` 内的显示单元格数。
///
/// 参数:
/// - `img_w`: 原图像素宽
/// - `img_h`: 原图像素高
/// - `max_cols`: 允许最大列数
/// - `max_rows`: 允许最大行数
/// - `cell_px`: 单元格像素 `(pw, ph)`
///
/// 返回:
/// - `(cols, rows)`，两者均至少为 1
pub fn fit_inline_cells(
    img_w: u32,
    img_h: u32,
    max_cols: usize,
    max_rows: usize,
    cell_px: (usize, usize),
) -> (usize, usize) {
    let w = usize::try_from(img_w.max(1)).unwrap_or(1);
    let h = usize::try_from(img_h.max(1)).unwrap_or(1);
    let pw = cell_px.0.max(1);
    let ph = cell_px.1.max(1);
    let max_cols = max_cols.max(1);
    let max_rows = max_rows.max(1);

    // 1. 以目标最大宽度为初值，小图不强行放大超过自然列数过多
    let natural_cols = w.div_ceil(pw).max(1);
    let mut cols = natural_cols.min(max_cols);
    let mut rows = h
        .saturating_mul(cols)
        .saturating_mul(pw)
        .div_ceil(w.saturating_mul(ph).max(1))
        .max(1);

    // 2. 若高度超限，按高度反推列宽再校验行数
    if rows > max_rows {
        rows = max_rows;
        cols = w
            .saturating_mul(rows)
            .saturating_mul(ph)
            .div_ceil(h.saturating_mul(pw).max(1))
            .clamp(1, max_cols);
        rows = h
            .saturating_mul(cols)
            .saturating_mul(pw)
            .div_ceil(w.saturating_mul(ph).max(1))
            .clamp(1, max_rows);
    }
    (cols, rows)
}
