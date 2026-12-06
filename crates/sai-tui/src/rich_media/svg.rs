//! 纯 Rust SVG 光栅化引擎（基于 `usvg` + `resvg`，带进程级系统字体库缓存与尺寸安全限额）。

use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail, ensure};

/// SVG 光栅化最长边像素上限（防超大画布耗尽内存）与默认 HiDPI 超采样倍率。
const MAX_EDGE_PX: f32 = 2048.0;
const SVG_HIDPI_SCALE: f32 = 2.0;

/// 返回进程级共享系统字体库（仅首次加载一次，避免每张 SVG/Mermaid 重复扫描磁盘字体）。
fn shared_fontdb() -> Arc<usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    Arc::clone(FONTDB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }))
}

/// 在后台线程异步预热系统字体库，避免用户收到首张 SVG/Mermaid 时主 UI 线程卡顿。
pub fn prewarm_fontdb_background() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("agy-fontdb-prewarm".into())
            .spawn(|| {
                let _ = shared_fontdb();
            });
    });
}

/// 构造复用了共享字体库的 `usvg::Options`。
fn usvg_options() -> usvg::Options<'static> {
    usvg::Options {
        default_size: usvg::Size::from_wh(800.0, 600.0)
            .unwrap_or_else(|| usvg::Size::from_wh(1.0, 1.0).expect("nonzero default size")),
        fontdb: shared_fontdb(),
        ..usvg::Options::default()
    }
}

/// 判断给定文本是否为完整的独立 SVG 文档（允许前置 `<?xml ...?>` 声明）。
///
/// 参数:
/// - `source`: 待检测文本
///
/// 返回:
/// - 去除空白后以 `<svg` 开头并以 `</svg>` 结尾时返回 `true`
pub fn is_svg_markup(source: &str) -> bool {
    let rest = skip_xml_declaration(source.trim()).trim_start();
    starts_with_svg_tag(rest) && ends_with_svg_close(rest)
}

/// 检测文本（如 SVG 文件内容或 Markdown `svg` 块）的原始矢量宽高尺寸。
///
/// 参数:
/// - `source`: SVG XML 字符串
///
/// 返回:
/// - 解析成功时返回 `Some((width_px, height_px))`
pub fn probe_svg_dimensions(source: &str) -> Option<(u32, u32)> {
    let trimmed = source.trim();
    if !is_svg_markup(trimmed) {
        return None;
    }
    let tree = usvg::Tree::from_str(trimmed, &usvg_options()).ok()?;
    let size = tree.size();
    let w = size.width().max(1.0);
    let h = size.height().max(1.0);
    let scale = (MAX_EDGE_PX / w).min(MAX_EDGE_PX / h).min(1.0);
    Some((
        (w * scale).round().max(1.0) as u32,
        (h * scale).round().max(1.0) as u32,
    ))
}

/// 将已校验为独立 SVG 文档的源码光栅化为透明底 PNG 字节。
///
/// 参数:
/// - `source`: SVG 源码
///
/// 返回:
/// - PNG 原始字节
pub fn render_svg_markup_to_png(source: &str) -> Result<Vec<u8>> {
    if !is_svg_markup(source) {
        bail!("content is not a standalone SVG document");
    }
    rasterize_svg_to_png(source.trim())
}

/// 将任意合法 SVG XML 光栅化为透明底 PNG 字节（供 SVG 块、Mermaid 产物与本地 `.svg` 文件共用）。
///
/// 参数:
/// - `source`: SVG XML 字符串
///
/// 返回:
/// - PNG 原始字节
pub fn rasterize_svg_to_png(source: &str) -> Result<Vec<u8>> {
    ensure!(!source.trim().is_empty(), "empty svg document");
    let tree = usvg::Tree::from_str(source, &usvg_options()).context("parse svg tree")?;
    let size = tree.size();
    let width = size.width().max(1.0);
    let height = size.height().max(1.0);
    // 按 2x HiDPI 倍率超采样光栅化（上限 MAX_EDGE_PX），确保终端缩放下文字与线条锐利清晰
    let scale = (MAX_EDGE_PX / width)
        .min(MAX_EDGE_PX / height)
        .min(SVG_HIDPI_SCALE);
    let pixel_width = (width * scale).round().max(1.0) as u32;
    let pixel_height = (height * scale).round().max(1.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixel_width, pixel_height)
        .context("allocate svg pixmap")?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        pixel_width as f32 / width,
        pixel_height as f32 / height,
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.encode_png().context("encode svg pixmap to png")
}

/// 将 SVG XML 光栅化为 `image::DynamicImage`（供 `term_image::decode` 直接预览本地 `.svg` 文件）。
///
/// 参数:
/// - `source`: SVG XML 字符串
///
/// 返回:
/// - 解码后的 RGBA `DynamicImage`
pub fn rasterize_svg_to_dynamic_image(source: &str) -> Result<image::DynamicImage> {
    let png = rasterize_svg_to_png(source)?;
    let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .context("load rasterized svg png")?;
    Ok(img)
}

fn skip_xml_declaration(source: &str) -> &str {
    let trimmed = source.trim_start();
    if !trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<?xml"))
    {
        return source;
    }
    match trimmed.find("?>") {
        Some(index) => &trimmed[index + 2..],
        None => source,
    }
}

fn starts_with_svg_tag(source: &str) -> bool {
    let Some(rest) = source.get(4..) else {
        return false;
    };
    source
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<svg"))
        && rest
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/'))
}

fn ends_with_svg_close(source: &str) -> bool {
    source.trim_end().to_ascii_lowercase().ends_with("</svg>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_rasterizes_standalone_svg() {
        let markup = r##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60" rx="8" fill="#89b4fa"/><circle cx="60" cy="30" r="16" fill="#1e1e2e"/></svg>"##;
        assert!(is_svg_markup(markup));
        assert_eq!(probe_svg_dimensions(markup), Some((120, 60)));
        let png = render_svg_markup_to_png(markup).expect("svg should rasterize");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(!is_svg_markup("<div>not svg</div>"));
    }
}
