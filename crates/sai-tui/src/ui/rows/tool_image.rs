//! 工具条图片预览卡片构建模块（参考 SAI `tool_view/image.rs` 与 `tool_view/read_image.rs`）。
//! 支持读图工具（如 `read_file` / `view_file`）、生图/截图工具、ACP 内联图片块及输出路径识别：
//! 默认在工具条下方直接展示紧凑小图（可一键收起/再展开），点击小图用系统看图器（`xdg-open`）打开原图；
//! 展开工具详情时展示完整路径与更大尺寸预览。

use std::path::PathBuf;

use ratatui::text::Span;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::acp::ToolImage;
use crate::linebreak;
use crate::term_image::{self, ImageSource};
use crate::theme;

use super::fold::{self, InlineAction, InlineButton};
use super::{BodyImageBlock, RenderRow, RowAction, RowCopyMeta};

/// 未展开工具详情时的紧凑默认小图尺寸上限（保持紧凑克制，兼容读图与生图场景）。
const TOOL_COMPACT_MAX_COLS: usize = 16;
const TOOL_COMPACT_MAX_ROWS: usize = 4;

/// 展开工具完整详情后的大图预览尺寸上限。
const TOOL_IMAGE_MAX_COLS: usize = 30;
const TOOL_IMAGE_MAX_ROWS: usize = 9;

/// 解析后的可展示工具图片项（预存单帧内复用的 `cache_key`，消除每图每帧多次 `fs::metadata`）。
#[derive(Debug, Clone)]
pub(super) struct ResolvedToolImage {
    pub source: ImageSource,
    pub cache_key: u64,
    pub display_path: Option<String>,
    /// 对应 `EntryKind::Tool.images` 中的原始下标（仅当来源为 ACP 显式图片时有效）
    pub explicit_index: Option<usize>,
}

/// 判断工具在当前状态下是否应在工具条下方默认展示紧凑小图（涵盖 `read_file` 读图、生图、截图等）。
///
/// 参数:
/// - `status`: 当前工具执行状态
/// - `images`: 已解析的可预览图片列表
///
/// 返回:
/// - 非失败/取消态且存在至少一张可预览图片时返回 `true`
pub(super) fn should_auto_preview_tool(status: &str, images: &[ResolvedToolImage]) -> bool {
    !images.is_empty()
        && !matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "failed" | "error" | "cancelled" | "canceled"
        )
}

fn push_unique_image(
    out: &mut Vec<ResolvedToolImage>,
    seen_keys: &mut Vec<u64>,
    source: ImageSource,
    display_path: Option<String>,
    explicit_index: Option<usize>,
) {
    if let Some(p) = display_path.as_deref()
        && out.iter().any(|item| item.display_path.as_deref() == Some(p))
    {
        return;
    }
    let key = source.cache_key();
    if !seen_keys.contains(&key) {
        seen_keys.push(key);
        out.push(ResolvedToolImage {
            source,
            cache_key: key,
            display_path,
            explicit_index,
        });
    }
}

/// 聚合工具条目关联的所有可预览图片（合并 ACP 显式图片、读图路径与输出 JSON/入参路径并去重）。
///
/// 参数:
/// - `explicit_images`: ACP 事件中直接携带的 `ToolImage`
/// - `read_path`: 读文件工具解析出的目标路径
/// - `output`: 工具纯文本或 JSON 输出
/// - `raw_input`: 工具原始入参
///
/// 返回:
/// - 去重后的可预览图片列表
pub(super) fn resolve_tool_images(
    explicit_images: &[ToolImage],
    read_path: Option<&str>,
    output: &str,
    raw_input: Option<&Value>,
) -> Vec<ResolvedToolImage> {
    let mut out: Vec<ResolvedToolImage> = Vec::new();
    let mut seen_keys = Vec::<u64>::new();

    // 1. 优先加入 ACP 显式解析出的图片块与路径，并保留原始索引防止去重/跳过导致打开错图
    for (orig_idx, img) in explicit_images.iter().enumerate() {
        if let Some(data) = &img.base64_data {
            let source = ImageSource::Base64 {
                mime_type: img
                    .mime_type
                    .clone()
                    .unwrap_or_else(|| "image/png".to_string()),
                data: std::sync::Arc::from(data.as_str()),
                path: img.path.as_deref().map(PathBuf::from),
            };
            push_unique_image(
                &mut out,
                &mut seen_keys,
                source,
                img.path.clone(),
                Some(orig_idx),
            );
        } else if let Some(path) = &img.path
            && term_image::is_supported_image_path(path)
            && term_image::cached_is_file(std::path::Path::new(path))
        {
            push_unique_image(
                &mut out,
                &mut seen_keys,
                ImageSource::LocalPath(PathBuf::from(path)),
                Some(path.clone()),
                Some(orig_idx),
            );
        }
    }

    // 2. 读图工具指向本地图片文件时补齐来源（若 ACP 已返回单张无路径 Base64 则合并路径避免双份重复）
    if let Some(p) = read_path
        && term_image::is_supported_image_path(p)
        && term_image::cached_is_file(std::path::Path::new(p))
    {
        if out.len() == 1
            && out[0].display_path.is_none()
            && let ImageSource::Base64 { path, .. } = &mut out[0].source
            && path.is_none()
        {
            *path = Some(PathBuf::from(p));
            out[0].display_path = Some(p.to_string());
            out[0].cache_key = out[0].source.cache_key();
        } else {
            push_unique_image(
                &mut out,
                &mut seen_keys,
                ImageSource::LocalPath(PathBuf::from(p)),
                Some(p.to_string()),
                None,
            );
        }
    }

    // 3. 兼容 JSON / 文本输出中返回的图片保存路径（先做首字符快速过滤，避免非 JSON 输出每帧触发解析）
    let trimmed_out = output.trim();
    if (trimmed_out.starts_with('{') || trimmed_out.starts_with('['))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed_out)
    {
        if let Some(arr) = val["images"].as_array() {
            for item in arr {
                if let Some(p) = item["local_path"]
                    .as_str()
                    .or_else(|| item["path"].as_str())
                    .filter(|p| {
                        term_image::is_supported_image_path(p)
                            && term_image::cached_is_file(std::path::Path::new(p))
                    })
                {
                    push_unique_image(
                        &mut out,
                        &mut seen_keys,
                        ImageSource::LocalPath(PathBuf::from(p)),
                        Some(p.to_string()),
                        None,
                    );
                }
            }
        }
        for key in ["local_path", "image_path", "saved_path", "path"] {
            if let Some(p) = val[key].as_str().filter(|p| {
                term_image::is_supported_image_path(p)
                    && term_image::cached_is_file(std::path::Path::new(p))
            }) {
                push_unique_image(
                    &mut out,
                    &mut seen_keys,
                    ImageSource::LocalPath(PathBuf::from(p)),
                    Some(p.to_string()),
                    None,
                );
            }
        }
    } else if let Some(rest) = trimmed_out.strip_prefix("[Image: source: ")
        && let Some((p, _)) = rest.rsplit_once(", image/")
        && term_image::cached_is_file(std::path::Path::new(p.trim()))
    {
        let clean = p.trim().to_string();
        push_unique_image(
            &mut out,
            &mut seen_keys,
            ImageSource::LocalPath(PathBuf::from(&clean)),
            Some(clean),
            None,
        );
    }

    // 4. 兼容工具入参中的本地图片路径（支持读图/生图/自定义看图工具）
    if let Some(inp) = raw_input {
        for key in [
            "Path",
            "path",
            "AbsolutePath",
            "FilePath",
            "file_path",
            "filePath",
            "ImagePath",
            "image_path",
            "output_path",
            "save_path",
            "OutputPath",
        ] {
            if let Some(raw) = inp[key].as_str() {
                let decoded = crate::acp::decode_acp_cwd(raw.trim());
                if term_image::is_supported_image_path(&decoded)
                    && term_image::cached_is_file(std::path::Path::new(&decoded))
                {
                    push_unique_image(
                        &mut out,
                        &mut seen_keys,
                        ImageSource::LocalPath(PathBuf::from(&decoded)),
                        Some(decoded),
                        None,
                    );
                }
            }
        }
    }

    out
}

/// 生成展示在工具标题行右侧的紧凑图片元信息徽标（如 `PNG 160×96` 或 `2 张图片` / `2 images`）。
pub(super) fn header_image_badge(
    images: &[ResolvedToolImage],
    tool_labels: super::ToolLabelStyle,
) -> Option<String> {
    let first = images.first()?;
    if images.len() > 1 {
        return Some(tool_labels.image_count_label(images.len()));
    }
    let fmt = first.source.format_badge();
    if let Some((w, h)) = term_image::probe_dimensions_with_key(&first.source, first.cache_key) {
        Some(format!("{fmt} {w}×{h}"))
    } else {
        Some(fmt.to_string())
    }
}

/// 生成工具图片区域的点击打开目标（有本地路径直接走 `links` / `xdg-open`，无路径走 `OpenToolImage`）。
fn tool_image_click_target(
    link_target: &Option<String>,
    img_idx: usize,
    col_start: u16,
    width: u16,
) -> (Vec<(u16, u16, String)>, Vec<InlineButton>) {
    let col_end = col_start.saturating_add(width);
    if let Some(path) = link_target {
        (vec![(col_start, col_end, path.clone())], Vec::new())
    } else {
        (
            Vec::new(),
            vec![InlineButton {
                col_start,
                col_end,
                action: InlineAction::OpenToolImage {
                    image_index: img_idx,
                },
            }],
        )
    }
}

/// 向正文行流追加工具条图片预览块，并同步登记高清图形放置锚点。
///
/// 参数:
/// - `entry_id`: 工具条目 ID
/// - `images`: 已解析的图片列表
/// - `expanded`: 当前工具卡片是否处于完整展开态（`false` 时渲染紧凑默认小图 + 收起控制条）
/// - `show_collapse_bar`: 完整展开态时是否在底部追加统一收起条
/// - `width`: 正文可用总列宽
/// - `out`: 正文行输出向量
/// - `inline_images`: 本帧正文内联图片块登记列表
#[allow(clippy::too_many_arguments)]
pub(super) fn push_tool_image_rows(
    entry_id: u64,
    images: &[ResolvedToolImage],
    expanded: bool,
    show_collapse_bar: bool,
    width: u16,
    tool_labels: super::ToolLabelStyle,
    out: &mut Vec<RenderRow>,
    inline_images: &mut Vec<BodyImageBlock>,
) {
    if images.is_empty() {
        return;
    }
    let inner_w = usize::from(width.saturating_sub(2)).max(4);
    let (max_cols, max_rows) = if expanded {
        (inner_w.min(TOOL_IMAGE_MAX_COLS), TOOL_IMAGE_MAX_ROWS)
    } else {
        (inner_w.min(TOOL_COMPACT_MAX_COLS), TOOL_COMPACT_MAX_ROWS)
    };
    let visible_count = if expanded { images.len() } else { 1 };

    for (idx, item) in images.iter().take(visible_count).enumerate() {
        // 1. 完整展开态展示完整可点击路径行；紧凑默认小图态保持极简，直接由标题与小图点击打开
        if expanded && let Some(path) = &item.display_path {
            let shown = linebreak::clip(path, inner_w.saturating_sub(4) as u16);
            let shown_w = u16::try_from(shown.width()).unwrap_or(0);
            let mut spans = vec![Span::styled(" • ", theme::faint())];
            spans.extend(crate::markdown::path_style::style_path_spans(&shown));
            out.push(RenderRow {
                entry_id,
                spans,
                links: vec![(3, 3 + shown_w, path.clone())],
                buttons: Vec::new(),
                action: RowAction::Toggle,
                copy_meta: RowCopyMeta::default(),
            });
        }

        // 2. 渲染有界缩略图（底层写入真彩半块行作为通用兜底/部分滚出过渡，同时注册高清锚点）
        if let Some(preview) =
            term_image::tool_image_preview_with_key(&item.source, item.cache_key, max_cols, max_rows)
        {
            let start_row = out.len();
            let col_offset = 2u16;
            let cols = u16::try_from(preview.cols).unwrap_or(1);
            let rows = u16::try_from(preview.rows).unwrap_or(1);
            let link_target = item.display_path.clone().or_else(|| {
                item.source
                    .local_path()
                    .map(|p| p.to_string_lossy().into_owned())
            });

            for hb_spans in &preview.halfblock_rows {
                let mut spans = Vec::with_capacity(hb_spans.len() + 1);
                spans.push(Span::raw("  "));
                spans.extend(hb_spans.iter().cloned());
                let click_idx = item.explicit_index.unwrap_or(idx);
                let (links, buttons) = tool_image_click_target(&link_target, click_idx, col_offset, cols);
                out.push(RenderRow {
                    entry_id,
                    spans,
                    links,
                    buttons,
                    action: RowAction::None,
                    copy_meta: RowCopyMeta {
                        content_left: col_offset,
                        decorative: true,
                        join_previous: false,
                    },
                });
            }

            inline_images.push(BodyImageBlock {
                slot_key: format!("tool:{entry_id}:{idx}"),
                row_index: start_row,
                col_offset,
                cols,
                rows,
                content_hash: item.cache_key,
                source: item.source.clone(),
                clear_halfblocks: true,
                placement_kind: crate::term_image::PlacementKind::ToolInline,
            });

            // 3. 完整展开态附带分辨率与真实可点击「打开原图」入口（不再误触收起）；紧凑小图态附带「▴ 收起小图」
            if expanded {
                let fmt = item.source.format_badge();
                let prefix = format!("  {fmt} {}×{} · ", preview.orig_width, preview.orig_height);
                let open_lbl = tool_labels.open_image_label();
                let cs = u16::try_from(prefix.width()).unwrap_or(u16::MAX);
                let ow = u16::try_from(open_lbl.width()).unwrap_or(0);
                let click_idx = item.explicit_index.unwrap_or(idx);
                let (links, buttons) = tool_image_click_target(&link_target, click_idx, cs, ow);
                out.push(RenderRow {
                    entry_id,
                    spans: vec![
                        Span::styled(prefix, theme::faint()),
                        Span::styled(open_lbl, theme::md_url()),
                    ],
                    links,
                    buttons,
                    action: RowAction::None,
                    copy_meta: RowCopyMeta {
                        content_left: 2,
                        decorative: true,
                        join_previous: false,
                    },
                });
            } else {
                let mut spans = vec![Span::raw("  ")];
                let mut buttons = Vec::new();
                let mut links = Vec::new();
                let mut col = 2usize;
                let collapse_lbl = tool_labels.image_toggle_label(true, true);
                let cw = collapse_lbl.width();
                spans.push(Span::styled(collapse_lbl, theme::dim()));
                buttons.push(InlineButton {
                    col_start: u16::try_from(col).unwrap_or(u16::MAX),
                    col_end: u16::try_from(col + cw).unwrap_or(u16::MAX),
                    action: InlineAction::ToggleToolImages,
                });
                col += cw;

                if images.len() > visible_count {
                    let rest = images.len() - visible_count;
                    let more = format!(" · +{rest}");
                    if col + more.width() <= usize::from(width) {
                        spans.push(Span::styled(more, theme::faint()));
                    }
                } else {
                    let sep = " · ";
                    let open_lbl = tool_labels.open_image_label();
                    if col + sep.width() + open_lbl.width() <= usize::from(width) {
                        spans.push(Span::styled(sep, theme::faint()));
                        col += sep.width();
                        let ow = u16::try_from(open_lbl.width()).unwrap_or(0);
                        let cs = u16::try_from(col).unwrap_or(u16::MAX);
                        spans.push(Span::styled(open_lbl, theme::md_url()));
                        let click_idx = item.explicit_index.unwrap_or(idx);
                        let (l, b) = tool_image_click_target(&link_target, click_idx, cs, ow);
                        links.extend(l);
                        buttons.extend(b);
                    }
                }
                out.push(RenderRow {
                    entry_id,
                    spans,
                    links,
                    buttons,
                    action: RowAction::None,
                    copy_meta: RowCopyMeta {
                        content_left: 2,
                        decorative: true,
                        join_previous: false,
                    },
                });
            }
        } else {
            out.push(RenderRow {
                entry_id,
                spans: vec![Span::styled(
                    crate::i18n::t(tool_labels, "  (图片预览不可用)", "  (Image preview unavailable)"),
                    theme::faint(),
                )],
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::Toggle,
                copy_meta: RowCopyMeta::default(),
            });
        }
    }

    if expanded && show_collapse_bar {
        out.push(fold::collapse_bar(entry_id, width, tool_labels));
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::ToolImage;
    use crate::app::App;
    use crate::term_image::{self, ImageProtocol, PlacementKind};
    use crate::theme::{self, ThemePreset};

    fn read_screen(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut s = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                s.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            s.push('\n');
        }
        s
    }

    #[test]
    fn read_file_image_tool_shows_compact_thumbnail_by_default_and_toggles() {
        theme::init(ThemePreset::CatppuccinMocha, true);
        term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));

        let tmp = std::env::temp_dir().join(format!(
            "agy-tui-read-img-test-{}.png",
            std::process::id()
        ));
        let png_bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            term_image::generate_demo_png_base64(),
        )
        .unwrap();
        std::fs::write(&tmp, png_bytes).unwrap();
        let path_str = tmp.to_string_lossy().into_owned();

        let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
        app.connecting = false;
        app.transcript.push_user("看看这张截图".into(), Vec::new());
        let tid = app.transcript.upsert_tool(
            "call_read_img".into(),
            Some("read_file".into()),
            Some(path_str.clone()),
            Some("read".into()),
            Some("completed".into()),
            Some(serde_json::json!({ "Path": path_str.clone() })),
            None,
            Vec::new(),
        );
        // 同时挂载无路径 Base64 图像块，验证不会重复渲染两份
        app.transcript.attach_tool_images(
            tid,
            vec![ToolImage {
                path: None,
                mime_type: Some("image/png".into()),
                base64_data: Some(term_image::generate_demo_png_base64()),
            }],
        );

        let mut term = Terminal::new(TestBackend::new(96, 28)).unwrap();

        // 1. 默认态：read_file 读图工具直接展示紧凑小图，且去重为 1 张图
        term.draw(|f| app.render(f)).unwrap();
        let initial = read_screen(&term);
        assert!(initial.contains("PNG 160×96"), "header should show single image badge:\n{initial}");
        assert!(!initial.contains("2 张图片"), "base64 + read_path must deduplicate:\n{initial}");
        assert!(initial.contains("▴ 收起小图"), "default read-image tool should show collapse button:\n{initial}");
        assert!(initial.contains('▀'), "default read-image tool should render thumbnail:\n{initial}");

        // 2. Kitty 协议下产出高清放置
        term_image::probe::test_override::set(Some(ImageProtocol::Kitty));
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(
            app.last_hits
                .image_placements
                .iter()
                .filter(|p| p.slot_key.starts_with("tool:") && p.kind == PlacementKind::ToolInline)
                .count(),
            1
        );

        // 3. 点击「▾ 收起小图」收起并在标题行出现「▸ 展开小图」
        term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));
        term.draw(|f| app.render(f)).unwrap();
        let (&btn_row, (_, btns)) = app
            .last_hits
            .inline_buttons
            .iter()
            .find(|(_, (_, bs))| {
                bs.iter()
                    .any(|b| matches!(b.action, super::InlineAction::ToggleToolImages))
            })
            .expect("find tool collapse button");
        let btn_col = app.last_hits.body.x + btns[0].col_start + 1;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
        let collapsed = read_screen(&term);
        assert!(collapsed.contains("展开小图"), "collapsed header should show expand button:\n{collapsed}");
        assert!(!collapsed.contains('▀'), "collapsed read-image tool must hide thumbnail:\n{collapsed}");

        // 4. 点击标题行「▸ 展开小图」重新展开小图
        let (&reopen_row, (_, reopen_btns)) = app
            .last_hits
            .inline_buttons
            .iter()
            .find(|(_, (_, bs))| {
                bs.iter()
                    .any(|b| matches!(b.action, super::InlineAction::ToggleToolImages))
            })
            .expect("find tool reopen button");
        let reopen_col = app.last_hits.body.x + reopen_btns[0].col_start + 1;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: reopen_col,
            row: reopen_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: reopen_col,
            row: reopen_row,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
        let reopened = read_screen(&term);
        assert!(reopened.contains('▀'), "re-expanded read-image tool should render thumbnail:\n{reopened}");

        let _ = std::fs::remove_file(tmp);
        term_image::probe::test_override::set(None);
    }
}
