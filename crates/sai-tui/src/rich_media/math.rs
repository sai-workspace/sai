//! 纯 Rust LaTeX 数学公式渲染器（基于 RaTeX，内置数学字体，零外部命令依赖）。
//! 支持块级公式、行内单行公式与表格单元格公式（自动裁切外圈透明留白以对齐正文基线）。

use anyhow::{Context, Result, ensure};
use image::{ImageEncoder, Rgba, RgbaImage};
use ratex_layout::{LayoutOptions, layout, to_display_list};
use ratex_parser::parser::parse;
use ratex_render::{RenderOptions, render_to_png};
use ratex_types::color::Color;
use ratex_types::math_style::MathStyle;

use super::MediaThemeColors;

/// 将块级 LaTeX 数学公式光栅化为透明底 PNG 字节（前景色随当前主题自适应）。
///
/// 参数:
/// - `source`: 原始 LaTeX 公式内容（不含外层 `$$`）
/// - `colors`: 当前主题配色
///
/// 返回:
/// - 成功返回 PNG 原始字节；解析或渲染失败返回错误（调用方应平滑回退公式源码）
pub fn render_display_math_png(source: &str, colors: MediaThemeColors) -> Result<Vec<u8>> {
    render_math_png(source, colors, MathStyle::Display, 32.0, 4.0, 2.5, false)
}

/// 将行内或表格单元格 LaTeX 公式光栅化为紧致透明底 PNG 字节（自动裁切多余透明边距）。
///
/// 参数:
/// - `source`: 原始 LaTeX 公式内容（不含外层 `$`）
/// - `colors`: 当前主题配色
/// - `display_style`: 为 `true` 时按 `Display` 样式排版（适合表格纯公式单元格中的积分/分式/矩阵）
///
/// 返回:
/// - 裁切透明边距并保留轻量呼吸留白后的透明底 PNG 字节
pub fn render_inline_math_png(
    source: &str,
    colors: MediaThemeColors,
    display_style: bool,
) -> Result<Vec<u8>> {
    let style = if display_style {
        MathStyle::Display
    } else {
        MathStyle::Text
    };
    let font_size = if display_style { 28.0 } else { 24.0 };
    render_math_png(source, colors, style, font_size, 2.0, 2.5, true)
}

fn render_math_png(
    source: &str,
    colors: MediaThemeColors,
    math_style: MathStyle,
    font_size: f32,
    padding: f32,
    dpr: f32,
    tight_crop: bool,
) -> Result<Vec<u8>> {
    let normalized = normalize_math_source(source);
    ensure!(!normalized.is_empty(), "empty math formula");

    // 1. 解析 LaTeX AST
    let ast = parse(&normalized).map_err(|e| anyhow::anyhow!("ratex parse failed: {e}"))?;

    // 2. 结合当前主题前景色执行排版
    let fg_hex = MediaThemeColors::hex(colors.math_fg);
    let fg_color = Color::parse(&fg_hex).unwrap_or(Color::BLACK);
    let layout_opts = LayoutOptions::default()
        .with_style(math_style)
        .with_color(fg_color);
    let layout_box = layout(&ast, &layout_opts);
    let display_list = to_display_list(&layout_box);

    // 3. 高清透明底光栅化为 PNG（2.5x DPR 确保 HiDPI 终端下字形锐利清晰）
    let render_opts = RenderOptions {
        font_size,
        padding,
        background_color: Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        },
        font_dir: String::new(),
        device_pixel_ratio: dpr,
    };
    let png = render_to_png(&display_list, &render_opts)
        .map_err(|e| anyhow::anyhow!("ratex render failed: {e}"))
        .context("render math png")?;
    ensure!(!png.is_empty(), "empty rendered math png");

    if !tight_crop {
        return Ok(png);
    }
    crop_transparent_png(&png)
}

/// 裁切公式 PNG 四周冗余透明留白并保留 2px 安全内边距，使 1 行行内公式比例饱满清晰。
fn crop_transparent_png(png_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .context("decode math png for crop")?
        .to_rgba8();
    let (w, h) = img.dimensions();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any = false;
    for (x, y, px) in img.enumerate_pixels() {
        if px[3] > 8 {
            any = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !any {
        return Ok(png_bytes.to_vec());
    }
    let pad = 2u32;
    let crop_w = max_x - min_x + 1;
    let crop_h = max_y - min_y + 1;
    let out_w = crop_w + pad * 2;
    let out_h = crop_h + pad * 2;
    let mut out = RgbaImage::from_pixel(out_w, out_h, Rgba([0, 0, 0, 0]));
    for y in 0..crop_h {
        for x in 0..crop_w {
            out.put_pixel(x + pad, y + pad, *img.get_pixel(min_x + x, min_y + y));
        }
    }
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(out.as_raw(), out_w, out_h, image::ExtendedColorType::Rgba8)
        .context("re-encode cropped math png")?;
    Ok(encoded)
}

/// 归一化多行空白，同时保留 `\\` 换行指令等合法 LaTeX 语法。
fn normalize_math_source(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_display_and_inline_latex_formulas_to_valid_png() {
        let colors = MediaThemeColors::current();
        let display =
            render_display_math_png(r"\int_0^\infty e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}", colors)
                .expect("ratex should render display formula");
        assert!(display.starts_with(b"\x89PNG\r\n\x1a\n"));

        let inline = render_inline_math_png(r"e^{i\pi} + 1 = 0", colors, false)
            .expect("ratex should render inline formula");
        assert!(inline.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(inline.len() > 128);
    }
}
