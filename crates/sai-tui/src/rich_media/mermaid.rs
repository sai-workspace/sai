//! 纯 Rust Mermaid 图表渲染器（基于 `mermaid-rs-renderer` 生成 SVG，再复用全局字体缓存经 `resvg` 光栅化）。

use anyhow::{Context, Result, ensure};

use super::{MediaThemeColors, svg};

/// 将 Mermaid 源码渲染为透明底高清 PNG 字节（配色随当前主题自动适配）。
///
/// 参数:
/// - `source`: Mermaid 图表源码（如 flowchart、sequenceDiagram、pie、erDiagram 等）
/// - `colors`: 当前主题配色
///
/// 返回:
/// - 成功返回 PNG 原始字节
pub fn render_mermaid_png(source: &str, colors: MediaThemeColors) -> Result<Vec<u8>> {
    let trimmed = source.trim();
    ensure!(!trimmed.is_empty(), "empty mermaid diagram");
    ensure!(
        has_valid_mermaid_header(trimmed),
        "unrecognized mermaid diagram header"
    );

    // 1. 根据当前主题构造透明底 Mermaid 渲染主题
    let theme = build_mermaid_theme(colors);

    // 2. 纯 Rust 布局并生成 SVG 矢量图
    let svg_markup = mermaid_rs_renderer::render_with_options(
        trimmed,
        mermaid_rs_renderer::RenderOptions {
            theme,
            layout: mermaid_rs_renderer::LayoutConfig::default(),
        },
    )
    .context("render mermaid to svg")?;

    // 3. 复用带系统字体缓存的 resvg 管线光栅化为 PNG（避免重复扫描系统字体）
    svg::rasterize_svg_to_png(&svg_markup).context("rasterize mermaid svg to png")
}

/// 校验 Mermaid 源码首条非注释/非 frontmatter 声明是否以标准图表类型开头，避免非法语法或流式半截词误渲染。
fn has_valid_mermaid_header(source: &str) -> bool {
    let mut lines = source.lines().map(str::trim).peekable();
    // 跳过可选 YAML frontmatter (`--- ... ---`)
    if lines.peek() == Some(&"---") {
        lines.next();
        for line in lines.by_ref() {
            if line == "---" {
                break;
            }
        }
    }
    let first = lines.find(|l| !l.is_empty() && !l.starts_with("%%"));
    let Some(header) = first else {
        return false;
    };
    let head = header
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        head.as_str(),
        "flowchart"
            | "graph"
            | "sequencediagram"
            | "classdiagram"
            | "classdiagram-v2"
            | "statediagram"
            | "statediagram-v2"
            | "erdiagram"
            | "gantt"
            | "pie"
            | "gitgraph"
            | "journey"
            | "mindmap"
            | "timeline"
            | "quadrantchart"
            | "requirementdiagram"
            | "c4context"
            | "c4container"
            | "c4component"
            | "c4dynamic"
            | "c4deployment"
            | "sankey-beta"
            | "xychart-beta"
            | "block-beta"
            | "packet-beta"
            | "kanban"
            | "architecture-beta"
            | "zenuml"
            | "radar-beta"
            | "treemap-beta"
    )
}

/// 依据当前 TUI 主题的明暗与色板构造协调的透明底 Mermaid 主题。
fn build_mermaid_theme(colors: MediaThemeColors) -> mermaid_rs_renderer::Theme {
    let mut theme = mermaid_rs_renderer::Theme::modern();
    theme.background = "transparent".to_string();
    theme.primary_text_color = MediaThemeColors::hex(colors.fg);
    theme.text_color = MediaThemeColors::hex(colors.fg);
    theme.line_color = MediaThemeColors::hex(colors.accent);
    theme.primary_color = MediaThemeColors::hex(colors.surface);
    theme.primary_border_color = MediaThemeColors::hex(colors.accent);
    theme.secondary_color = MediaThemeColors::hex(colors.surface);
    theme.tertiary_color = "transparent".to_string();
    theme.edge_label_background = "transparent".to_string();
    theme
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_mermaid_flowchart_and_pie_to_valid_png() {
        let colors = MediaThemeColors::current();
        let flow = "flowchart LR\n    A[Input] --> B[Renderer]\n    B --> C{Protocol}\n";
        let png = render_mermaid_png(flow, colors).expect("mermaid flowchart should render");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let pie = "pie title Share\n    \"Alpha\" : 65\n    \"Beta\" : 35\n";
        let pie_png = render_mermaid_png(pie, colors).expect("mermaid pie should render");
        assert!(pie_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
