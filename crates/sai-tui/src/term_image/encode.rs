//! 终端图片多协议编码器：支持 Kitty Graphics（传输/放置分离 + 定向清理）、iTerm2、Sixel 与 ratatui 真彩半块。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use base64::Engine;
use image::{DynamicImage, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};
use ratatui::style::{Color, Style};
use ratatui::text::Span;

use super::probe::ImageProtocol;

const KITTY_CHUNK_SIZE: usize = 4096;
const MAX_INLINE_NATIVE_EDGE: u32 = 1600;
const SIXEL_COLOR_STEPS: [u8; 6] = [0, 51, 102, 153, 204, 255];

/// 删除当前终端全部 Kitty 图片放置并释放对应显存位图（用于退出或切换外置编辑器）。
pub const KITTY_DELETE_ALL_PLACEMENTS: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

/// 生成按 `image_id` 释放终端 Kitty 显存位图数据的控制序列（大写 `d=I`）。
///
/// 参数:
/// - `image_id`: 待释放的 Kitty 图像编号
///
/// 返回:
/// - 完整的 Kitty APC 清理指令
pub fn kitty_delete_image_data(image_id: u32) -> String {
    format!("\x1b_Ga=d,d=I,q=2,i={image_id}\x1b\\")
}

/// 原生图形协议编码产物（传输载荷与轻量放置指令分离）。
#[derive(Debug, Clone)]
pub struct EncodedGraphic {
    pub protocol: ImageProtocol,
    pub image_id: u32,
    pub transmission: Option<String>,
    pub payload: String,
    pub cleanup: String,
}

/// 将不透明 RGB 画布（如输入框 `6x3` 带边框缩略图）编码为指定原生图形协议载荷。
pub fn encode_native_graphic(
    canvas: &RgbImage,
    cols: usize,
    rows: usize,
    cell_px: (usize, usize),
    protocol: ImageProtocol,
) -> Result<EncodedGraphic> {
    let cols = cols.max(1);
    let rows = rows.max(1);
    match protocol {
        ImageProtocol::Kitty => {
            let png = encode_rgb_png(canvas)?;
            Ok(build_kitty_graphic_rect(&png, cols, rows, None))
        }
        ImageProtocol::Iterm => {
            let png = encode_rgb_png(canvas)?;
            Ok(build_iterm_graphic(&png, cols, rows))
        }
        ImageProtocol::Sixel => {
            let scaled = fit_rgb_for_sixel(canvas, cols, rows, cell_px);
            Ok(EncodedGraphic {
                protocol,
                image_id: 0,
                transmission: None,
                payload: encode_sixel_rgb(&scaled),
                cleanup: String::new(),
            })
        }
        ImageProtocol::Halfblock => Ok(empty_graphic(protocol)),
    }
}

/// 将透明底 RGBA 画布编码为原生图形协议载荷（Kitty/iTerm2 完整保留 Alpha 透明背景；Sixel 按目标单元格像素缩放混底）。
///
/// 参数:
/// - `canvas`: 带透明通道的高清 RGBA 画布
/// - `cols`: 声明占用的终端列数
/// - `rows`: 声明占用的终端行数
/// - `cell_px`: 终端单元格像素 `(pw, ph)`（供 Sixel 精确缩放到目标单元格范围，防止 1:1 像素冲毁布局）
/// - `protocol`: 目标图形协议
/// - `sixel_bg`: 仅 Sixel 协议无透明通道时使用的混底 RGB
/// - `kitty_src_rect`: 可选的 Kitty 源矩形裁剪 `(x, y, w, h)`，允许滚动裁剪复用整图 `image_id` 零重传
///
/// 返回:
/// - 编码后的 `EncodedGraphic`
pub fn encode_native_rgba_graphic(
    canvas: &RgbaImage,
    cols: usize,
    rows: usize,
    cell_px: (usize, usize),
    protocol: ImageProtocol,
    sixel_bg: [u8; 3],
    kitty_src_rect: Option<(u32, u32, u32, u32)>,
) -> Result<EncodedGraphic> {
    let cols = cols.max(1);
    let rows = rows.max(1);
    match protocol {
        ImageProtocol::Kitty => {
            let png = encode_rgba_png(canvas)?;
            Ok(build_kitty_graphic_rect(&png, cols, rows, kitty_src_rect))
        }
        ImageProtocol::Iterm => {
            let png = encode_rgba_png(canvas)?;
            Ok(build_iterm_graphic(&png, cols, rows))
        }
        ImageProtocol::Sixel => {
            let flat = flatten_rgba_to_rgb(canvas, sixel_bg);
            let scaled = fit_rgb_for_sixel(&flat, cols, rows, cell_px);
            Ok(EncodedGraphic {
                protocol,
                image_id: 0,
                transmission: None,
                payload: encode_sixel_rgb(&scaled),
                cleanup: String::new(),
            })
        }
        ImageProtocol::Halfblock => Ok(empty_graphic(protocol)),
    }
}

/// 计算整图按可见行范围裁剪在高清画布中的像素源矩形 `(0, y0, width, slice_h)`。
///
/// 参数:
/// - `canvas_w`: 完整画布像素宽
/// - `canvas_h`: 完整画布像素高
/// - `crop_top_rows`: 顶部滚出视口的行数
/// - `visible_rows`: 当前可见行数
/// - `total_rows`: 图片原始总行数
///
/// 返回:
/// - 需要裁剪时返回 `Some((0, y0, canvas_w, slice_h))`，完整可见返回 `None`
pub fn compute_crop_pixel_rect(
    canvas_w: u32,
    canvas_h: u32,
    crop_top_rows: u16,
    visible_rows: u16,
    total_rows: u16,
) -> Option<(u32, u32, u32, u32)> {
    let total = u64::from(total_rows.max(1));
    let top = u64::from(crop_top_rows).min(total.saturating_sub(1));
    let vis = u64::from(visible_rows.max(1)).min(total.saturating_sub(top));
    if top == 0 && vis == total {
        return None;
    }
    let h = u64::from(canvas_h.max(1));
    let y0 = ((top * h) / total).min(h.saturating_sub(1)) as u32;
    let y1 = (((top + vis) * h).div_ceil(total)).clamp(u64::from(y0) + 1, h) as u32;
    let slice_h = (y1 - y0).max(1);
    Some((0, y0, canvas_w.max(1), slice_h))
}

fn build_kitty_graphic_rect(
    png: &[u8],
    cols: usize,
    rows: usize,
    src_rect: Option<(u32, u32, u32, u32)>,
) -> EncodedGraphic {
    let image_id = kitty_image_id(png);
    let placement_id = next_kitty_placement_id();
    let transmission = kitty_transmission_payload(image_id, png);
    let payload = if let Some((x, y, w, h)) = src_rect {
        format!(
            "\x1b_Ga=p,q=2,C=1,i={image_id},p={placement_id},x={x},y={y},w={w},h={h},c={cols},r={rows}\x1b\\"
        )
    } else {
        format!("\x1b_Ga=p,q=2,C=1,i={image_id},p={placement_id},c={cols},r={rows}\x1b\\")
    };
    let cleanup = format!("\x1b_Ga=d,d=i,q=2,i={image_id},p={placement_id}\x1b\\");
    EncodedGraphic {
        protocol: ImageProtocol::Kitty,
        image_id,
        transmission: Some(transmission),
        payload,
        cleanup,
    }
}

fn fit_rgb_for_sixel(
    canvas: &RgbImage,
    cols: usize,
    rows: usize,
    cell_px: (usize, usize),
) -> RgbImage {
    let target_w =
        (cols.saturating_mul(cell_px.0)).clamp(1, MAX_INLINE_NATIVE_EDGE as usize) as u32;
    let target_h =
        (rows.saturating_mul(cell_px.1)).clamp(1, MAX_INLINE_NATIVE_EDGE as usize) as u32;
    if canvas.width() <= target_w && canvas.height() <= target_h {
        return canvas.clone();
    }
    DynamicImage::ImageRgb8(canvas.clone())
        .resize(target_w, target_h, image::imageops::FilterType::Triangle)
        .to_rgb8()
}

fn build_iterm_graphic(png: &[u8], cols: usize, rows: usize) -> EncodedGraphic {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let payload = format!(
        "\x1b]1337;File=inline=1;width={cols};height={rows};preserveAspectRatio=1:{b64}\x07"
    );
    EncodedGraphic {
        protocol: ImageProtocol::Iterm,
        image_id: 0,
        transmission: None,
        payload,
        cleanup: String::new(),
    }
}

fn empty_graphic(protocol: ImageProtocol) -> EncodedGraphic {
    EncodedGraphic {
        protocol,
        image_id: 0,
        transmission: None,
        payload: String::new(),
        cleanup: String::new(),
    }
}

/// 将任意 `DynamicImage` 转为保留原生高分辨率与透明背景的整格 RGBA 画布（避免 HiDPI 下压糊并去掉实色底框）。
///
/// 参数:
/// - `img`: 已解码图片
/// - `cols`: 目标终端列数
/// - `rows`: 目标终端行数
/// - `cell_px`: 终端单元格像素 `(pw, ph)`
/// - `center_x`: 为 `true` 时水平居中（适合行内与表格公式），否则水平左对齐
///
/// 返回:
/// - 宽高比与 `(cols * pw, rows * ph)` 严格一致的透明底高清 `RgbaImage`
pub fn rasterize_inline_rgba(
    img: &DynamicImage,
    cols: usize,
    rows: usize,
    cell_px: (usize, usize),
    center_x: bool,
) -> RgbaImage {
    let grid_w = (cols.saturating_mul(cell_px.0)).max(1) as f64;
    let grid_h = (rows.saturating_mul(cell_px.1)).max(1) as f64;
    let src_w = img.width().max(1) as f64;
    let src_h = img.height().max(1) as f64;

    // 1. 保持原图原生像素清晰度（不强行降采样到 8×16 逻辑像素），超出上限时等比缩放维持严格纵横比
    let max_edge = f64::from(MAX_INLINE_NATIVE_EDGE);
    let desired_scale = (src_w / grid_w).max(src_h / grid_h).max(1.0);
    let max_scale = (max_edge / grid_w).min(max_edge / grid_h);
    let scale = if max_scale < 1.0 {
        max_scale
    } else {
        desired_scale.min(max_scale)
    };
    let canvas_w = (grid_w * scale).round().clamp(8.0, max_edge) as u32;
    let canvas_h = (grid_h * scale).round().clamp(8.0, max_edge) as u32;

    let fitted = if img.width() > canvas_w || img.height() > canvas_h {
        img.resize(canvas_w, canvas_h, image::imageops::FilterType::Lanczos3)
            .to_rgba8()
    } else {
        img.to_rgba8()
    };

    // 2. 贴到全透明画布（块级图左对齐贴合正文，行内/表格公式水平居中更协调）
    let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, Rgba([0, 0, 0, 0]));
    let left = if center_x {
        (canvas_w.saturating_sub(fitted.width())) / 2
    } else {
        0
    };
    let top = (canvas_h.saturating_sub(fitted.height())) / 2;
    for (x, y, px) in fitted.enumerate_pixels() {
        if left + x < canvas_w && top + y < canvas_h {
            canvas.put_pixel(left + x, top + y, *px);
        }
    }
    canvas
}

/// 按可见行切片垂直裁切高清透明 RGBA 画布，供图片滚动超出视口上/下边缘时保持高清不回退半块。
///
/// 参数:
/// - `canvas`: 完整整图的高清 RGBA 画布（对应 `total_rows` 行）
/// - `crop_top_rows`: 顶部滚出视口的行数
/// - `visible_rows`: 当前落入视口内的可见行数
/// - `total_rows`: 图片原始总行数
///
/// 返回:
/// - 仅包含可见行区域的透明底 RGBA 切片画布
pub fn crop_rgba_rows(
    canvas: &RgbaImage,
    crop_top_rows: u16,
    visible_rows: u16,
    total_rows: u16,
) -> RgbaImage {
    let total = u64::from(total_rows.max(1));
    let top = u64::from(crop_top_rows).min(total.saturating_sub(1));
    let vis = u64::from(visible_rows.max(1)).min(total.saturating_sub(top));
    if top == 0 && vis == total {
        return canvas.clone();
    }
    let h = u64::from(canvas.height().max(1));
    let y0 = ((top * h) / total).min(h.saturating_sub(1)) as u32;
    let y1 = (((top + vis) * h).div_ceil(total)).clamp(u64::from(y0) + 1, h) as u32;
    let slice_h = (y1 - y0).max(1);
    image::imageops::crop_imm(canvas, 0, y0, canvas.width(), slice_h).to_image()
}

fn flatten_rgba_to_rgb(rgba: &RgbaImage, bg_rgb: [u8; 3]) -> RgbImage {
    let mut canvas = RgbImage::from_pixel(rgba.width(), rgba.height(), Rgb(bg_rgb));
    for (x, y, px) in rgba.enumerate_pixels() {
        let a = u32::from(px[3]);
        let inv = 255 - a;
        let blended = [
            ((u32::from(px[0]) * a + u32::from(bg_rgb[0]) * inv + 127) / 255) as u8,
            ((u32::from(px[1]) * a + u32::from(bg_rgb[1]) * inv + 127) / 255) as u8,
            ((u32::from(px[2]) * a + u32::from(bg_rgb[2]) * inv + 127) / 255) as u8,
        ];
        canvas.put_pixel(x, y, Rgb(blended));
    }
    canvas
}

/// 将图片渲染为 `ratatui` 原生真彩半块字符行（每格垂直承载 2 个像素，全终端通用零乱码）。
///
/// 参数:
/// - `img`: 已解码图片
/// - `cols`: 目标终端列数
/// - `rows`: 目标终端行数
/// - `bg_rgb`: 透明背景混合 RGB
///
/// 返回:
/// - 长度为 `rows` 的 `Span` 行集合，每行显示宽度严格等于 `cols`
pub fn encode_halfblock_rows(
    img: &DynamicImage,
    cols: usize,
    rows: usize,
    bg_rgb: [u8; 3],
) -> Vec<Vec<Span<'static>>> {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let px_h = rows * 2;
    // 等比缩放并居中贴到透明画布，避免 resize_exact 拉伸变形
    let fitted = img
        .resize(
            cols as u32,
            px_h as u32,
            image::imageops::FilterType::Triangle,
        )
        .to_rgba8();
    let mut resized = RgbaImage::from_pixel(cols as u32, px_h as u32, Rgba([0, 0, 0, 0]));
    let off_x = (cols as u32).saturating_sub(fitted.width()) / 2;
    let off_y = (px_h as u32).saturating_sub(fitted.height()) / 2;
    for (x, y, px) in fitted.enumerate_pixels() {
        if off_x + x < cols as u32 && off_y + y < px_h as u32 {
            resized.put_pixel(off_x + x, off_y + y, *px);
        }
    }
    let blend = |px: &image::Rgba<u8>| -> Option<Color> {
        let a = u32::from(px[3]);
        if a < 16 {
            return None;
        }
        if a >= 250 {
            return Some(Color::Rgb(px[0], px[1], px[2]));
        }
        let inv = 255 - a;
        Some(Color::Rgb(
            ((u32::from(px[0]) * a + u32::from(bg_rgb[0]) * inv + 127) / 255) as u8,
            ((u32::from(px[1]) * a + u32::from(bg_rgb[1]) * inv + 127) / 255) as u8,
            ((u32::from(px[2]) * a + u32::from(bg_rgb[2]) * inv + 127) / 255) as u8,
        ))
    };

    let mut out = Vec::with_capacity(rows);
    for row in 0..rows {
        let y_top = (row * 2) as u32;
        let y_bot = y_top + 1;
        let mut spans = Vec::with_capacity(cols);
        for x in 0..cols as u32 {
            let top = blend(resized.get_pixel(x, y_top));
            let bot = blend(resized.get_pixel(x, y_bot));
            match (top, bot) {
                (None, None) => spans.push(Span::raw(" ")),
                (Some(fg), None) => spans.push(Span::styled("▀", Style::new().fg(fg))),
                (None, Some(fg)) => spans.push(Span::styled("▄", Style::new().fg(fg))),
                (Some(fg), Some(bg)) => spans.push(Span::styled("▀", Style::new().fg(fg).bg(bg))),
            }
        }
        out.push(spans);
    }
    out
}

fn encode_rgb_png(canvas: &RgbImage) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(
        canvas.as_raw(),
        canvas.width(),
        canvas.height(),
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(png)
}

fn encode_rgba_png(canvas: &RgbaImage) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(
        canvas.as_raw(),
        canvas.width(),
        canvas.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(png)
}

fn kitty_transmission_payload(image_id: u32, png_bytes: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    let mut out = String::with_capacity(encoded.len() + 128);
    let mut chunks = encoded.as_bytes().chunks(KITTY_CHUNK_SIZE).peekable();
    if let Some(first) = chunks.next() {
        let more = usize::from(chunks.peek().is_some());
        out.push_str(&format!(
            "\x1b_Ga=t,t=d,f=100,q=2,i={image_id},m={more};{}\x1b\\",
            String::from_utf8_lossy(first)
        ));
    }
    while let Some(chunk) = chunks.next() {
        let more = usize::from(chunks.peek().is_some());
        out.push_str(&format!(
            "\x1b_Gm={more};{}\x1b\\",
            String::from_utf8_lossy(chunk)
        ));
    }
    out
}

fn kitty_image_id(bytes: &[u8]) -> u32 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    let id = h.finish() as u32;
    if id == 0 { 1 } else { id }
}

fn next_kitty_placement_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    if id == 0 { 1 } else { id }
}

/// 精简 216 色 Sixel 编码器（支持 RLE 游程压缩，不带尾部换行，由布局层控制占位）。
fn encode_sixel_rgb(canvas: &RgbImage) -> String {
    let width = canvas.width() as usize;
    let height = canvas.height() as usize;
    let quant = |c: u8| -> usize { ((usize::from(c) * 5 + 127) / 255).min(5) };

    let mut palette_indices = Vec::with_capacity(width * height);
    let mut used = [false; 216];
    for px in canvas.pixels() {
        let idx = quant(px[0]) * 36 + quant(px[1]) * 6 + quant(px[2]);
        used[idx] = true;
        palette_indices.push(idx as u8);
    }

    let mut out = format!("\x1bPq\"1;1;{width};{height}");
    for (idx, is_used) in used.iter().enumerate() {
        if !is_used {
            continue;
        }
        let r = (u32::from(SIXEL_COLOR_STEPS[idx / 36]) * 100 + 127) / 255;
        let g = (u32::from(SIXEL_COLOR_STEPS[(idx / 6) % 6]) * 100 + 127) / 255;
        let b = (u32::from(SIXEL_COLOR_STEPS[idx % 6]) * 100 + 127) / 255;
        out.push_str(&format!("#{idx};2;{r};{g};{b}"));
    }

    for band_y in (0..height).step_by(6) {
        let mut band_colors = [false; 216];
        let band_h = (height - band_y).min(6);
        for dy in 0..band_h {
            let row_off = (band_y + dy) * width;
            for x in 0..width {
                band_colors[usize::from(palette_indices[row_off + x])] = true;
            }
        }
        let mut first_color = true;
        for (color_idx, active) in band_colors.iter().enumerate() {
            if !active {
                continue;
            }
            if !first_color {
                out.push('$');
            }
            first_color = false;
            out.push_str(&format!("#{color_idx}"));

            let mut run_ch: Option<char> = None;
            let mut run_len = 0usize;
            let flush = |dst: &mut String, ch: Option<char>, len: usize| {
                if let Some(c) = ch {
                    if len >= 4 {
                        dst.push_str(&format!("!{len}{c}"));
                    } else {
                        for _ in 0..len {
                            dst.push(c);
                        }
                    }
                }
            };
            for x in 0..width {
                let mut mask = 0u8;
                for dy in 0..band_h {
                    if usize::from(palette_indices[(band_y + dy) * width + x]) == color_idx {
                        mask |= 1 << dy;
                    }
                }
                let ch = char::from(b'?' + mask);
                if run_ch == Some(ch) {
                    run_len += 1;
                } else {
                    flush(&mut out, run_ch, run_len);
                    run_ch = Some(ch);
                    run_len = 1;
                }
            }
            flush(&mut out, run_ch, run_len);
        }
        if band_y + 6 < height {
            out.push('-');
        }
    }
    out.push_str("\x1b\\");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kitty_native_crop_rect_reuses_same_image_id_with_pixel_source_bounds() {
        let crop = compute_crop_pixel_rect(120, 200, 3, 5, 10).expect("valid pixel crop");
        assert_eq!(crop, (0, 60, 120, 100));
        let fake_png = b"fake-png-payload-for-id";
        let g_full = build_kitty_graphic_rect(fake_png, 12, 10, None);
        let g_crop = build_kitty_graphic_rect(fake_png, 12, 5, Some(crop));
        assert_eq!(
            g_full.image_id, g_crop.image_id,
            "cropped scroll frame must reuse the full image's kitty image_id"
        );
        assert!(
            g_crop.payload.contains(&format!("i={}", g_crop.image_id))
                && g_crop.payload.contains("x=0,y=60,w=120,h=100")
                && g_crop.payload.contains("c=12,r=5"),
            "unexpected kitty placement sequence: {}",
            g_crop.payload
        );
        assert_eq!(kitty_delete_image_data(42), "\x1b_Ga=d,d=I,q=2,i=42\x1b\\");
    }

    #[test]
    fn sixel_fit_downsamples_oversized_image_to_cell_pixel_bounds() {
        let big = RgbImage::from_pixel(1200, 900, image::Rgb([64, 128, 220]));
        let fitted = fit_rgb_for_sixel(&big, 20, 8, (8, 16));
        assert!(fitted.width() <= 160 && fitted.height() <= 128);
        assert!(fitted.width() > 0 && fitted.height() > 0);
    }
}
