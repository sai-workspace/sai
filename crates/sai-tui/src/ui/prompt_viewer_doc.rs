//! 【界面层】【离屏阅读器 Markdown 排版与语法着色】复用 `crate::markdown::render_rich` 与
//! `resources/code.json` 词法高亮器，将系统提示词、指令文件、XML 区块与工具 JSON Schema
//! 渲染为完整带样式的 `MdLine` 序列，并支持无损叠加搜索高亮。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::acp::{SystemPromptSnapshot, ToolDefinitionSnapshot};
use crate::app::prompt_viewer::PromptViewerTab;
use crate::markdown::{self, MdLine};
use crate::theme;

use super::rows::BodyImageBlock;

/// 离屏阅读器文档渲染结果（保存带语法着色的 `MdLine`、纯文本索引与原生公式/图片锚点）。
#[derive(Debug, Clone, Default)]
pub struct RenderedPromptDoc {
    pub lines: Vec<MdLine>,
    pub plain_lines: Vec<String>,
    pub images: Vec<BodyImageBlock>,
}

/// 【界面层】【渲染离屏阅读器 Markdown 文档】将快照组装为结构化 Markdown（含 XML/JSON 围栏代码块），
/// 复用 `crate::markdown::render_rich` 完成标题、表格、列表、行内代码与 Schema 词法高亮渲染。
///
/// 参数:
/// - `snap`: 当前会话系统提示词与工具定义快照
/// - `tab`: 当前选中的展示页签
/// - `expand_schemas`: 是否展开各工具的完整 JSON Schema 代码块
/// - `wrap_lines`: 是否按视口列宽自动软折行（关闭时以宽画布渲染避免折行）
/// - `text_width`: 正文视口可用列宽
///
/// 返回:
/// - 包含所有已着色 `MdLine` 与纯文本检索行的 `RenderedPromptDoc`
pub fn render_prompt_document(
    snap: &SystemPromptSnapshot,
    tab: PromptViewerTab,
    expand_schemas: bool,
    wrap_lines: bool,
    text_width: u16,
    lang: crate::i18n::UiLang,
) -> RenderedPromptDoc {
    let md = build_tab_markdown(snap, tab, expand_schemas, lang);
    render_markdown_document(&md, wrap_lines, text_width)
}

/// 【界面层】【通用 Markdown 离屏文档渲染】复用 `crate::markdown::render_rich` 生成带语法着色的
/// `MdLine` 序列与纯文本行索引，供 `/system-prompt`、`/skills` 与 `/memory` 离屏预览共用。
///
/// 参数:
/// - `md`: 原始 Markdown 文本
/// - `wrap_lines`: 是否按目标列宽自动软折行
/// - `text_width`: 正文视口可用列宽
///
/// 返回:
/// - 渲染后的 `RenderedPromptDoc`
pub fn render_markdown_document(
    md: &str,
    wrap_lines: bool,
    text_width: u16,
) -> RenderedPromptDoc {
    let render_width = if wrap_lines {
        text_width.max(16)
    } else {
        let longest = md.lines().map(str::len).max().unwrap_or(80);
        u16::try_from(longest.saturating_add(8))
            .unwrap_or(512)
            .clamp(text_width.max(16), 512)
    };
    let res = markdown::render_rich(md, render_width);
    let plain_lines = res.lines.iter().map(extract_md_line_plain_text).collect();
    let images = res
        .images
        .into_iter()
        .enumerate()
        .map(|(idx, img)| BodyImageBlock {
            slot_key: format!(
                "offscreen-md-{}-{idx}-{}",
                img.kind_label, img.content_hash
            ),
            row_index: img.row_index,
            col_offset: img.col_offset,
            cols: img.cols,
            rows: img.rows,
            source: img.source,
            content_hash: img.content_hash,
            placement_kind: img.placement_kind,
            clear_halfblocks: img.clear_halfblocks,
        })
        .collect();
    RenderedPromptDoc {
        lines: res.lines,
        plain_lines,
        images,
    }
}

/// 提取单行 `MdLine` 的纯文本内容（用于搜索匹配与行号定位）。
///
/// 参数:
/// - `line`: Markdown 渲染出的单行 `MdLine`
///
/// 返回:
/// - 拼接所有 `Span` 后的纯文本字符串
pub fn extract_md_line_plain_text(line: &MdLine) -> String {
    let mut out = String::new();
    for s in &line.lead {
        out.push_str(&s.content);
    }
    for s in &line.folded.spans {
        out.push_str(&s.content);
    }
    out
}

/// 将单行 `MdLine` 转为 ratatui `Line`，在保留全部 Markdown 与 JSON/XML 语法着色的同时叠加搜索高亮。
///
/// 参数:
/// - `md_line`: 已渲染的 Markdown 行
/// - `plain`: 该行对应的纯文本缓存
/// - `search_needle`: 小写规范化搜索词（为空时原样返回）
/// - `is_current_match`: 当前行是否为 `n`/`N` 聚焦中的命中行
///
/// 返回:
/// - 可直接交给 `Paragraph` 渲染的 `Line<'static>`
pub(super) fn md_line_to_ratatui_line(
    md_line: &MdLine,
    plain: &str,
    search_needle: &str,
    is_current_match: bool,
) -> Line<'static> {
    let spans = md_line.to_spans();
    if search_needle.is_empty() {
        return Line::from(spans);
    }
    let lower = plain.to_ascii_lowercase();
    if !lower.contains(search_needle) {
        return Line::from(spans);
    }
    overlay_search_on_spans(spans, plain, &lower, search_needle, is_current_match)
}

/// 在已着色的 `Span` 列表上按精确字节区间叠加搜索高亮，保留非匹配片段原有语法着色与卡片底色。
fn overlay_search_on_spans(
    spans: Vec<Span<'static>>,
    plain: &str,
    plain_lower: &str,
    needle_lower: &str,
    is_current_match: bool,
) -> Line<'static> {
    let p = theme::palette();
    let hit_style = if is_current_match {
        theme::picked_bar()
    } else {
        Style::new()
            .fg(p.accent)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };

    // 1. 若大小写转换改变字节长度（极少数非 ASCII Unicode 情形），降级整行高亮以保证 UTF-8 安全
    if plain_lower.len() != plain.len() {
        let highlighted: Vec<Span<'static>> = spans
            .into_iter()
            .map(|s| Span::styled(s.content, hit_style))
            .collect();
        return Line::from(highlighted);
    }

    // 2. 收集本行所有不重叠匹配字节区间
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = plain_lower[pos..].find(needle_lower) {
        let start = pos + rel;
        let end = start + needle_lower.len();
        ranges.push((start, end));
        pos = end;
    }
    if ranges.is_empty() {
        return Line::from(spans);
    }

    // 3. 逐个 Span 按命中边界切分，仅覆盖命中子串样式，保留其余片段原 Markdown / JSON 语法色
    let mut out: Vec<Span<'static>> = Vec::with_capacity(spans.len() + ranges.len() * 2);
    let mut global_offset = 0usize;
    for span in spans {
        let text = span.content.as_ref();
        let span_start = global_offset;
        let span_end = span_start + text.len();
        let orig_style = span.style;

        let mut local = 0usize;
        for &(m_start, m_end) in &ranges {
            if m_end <= span_start {
                continue;
            }
            if m_start >= span_end {
                break;
            }
            let rel_start = m_start.saturating_sub(span_start);
            let rel_end = m_end.min(span_end) - span_start;
            if rel_start > local
                && text.is_char_boundary(local)
                && text.is_char_boundary(rel_start)
            {
                out.push(Span::styled(text[local..rel_start].to_string(), orig_style));
            }
            if rel_end > rel_start
                && text.is_char_boundary(rel_start)
                && text.is_char_boundary(rel_end)
            {
                out.push(Span::styled(text[rel_start..rel_end].to_string(), hit_style));
                local = rel_end;
            }
        }
        if local < text.len() && text.is_char_boundary(local) {
            out.push(Span::styled(text[local..].to_string(), orig_style));
        }
        global_offset = span_end;
    }
    Line::from(out)
}

/// 将 `SystemPromptSnapshot` 按目标页签组装为标准 Markdown（XML 容器与 JSON Schema 自动围栏着色，供渲染与复制共用）。
///
/// 参数:
/// - `snap`: 当前会话系统提示词与工具定义快照
/// - `tab`: 当前选中的展示页签
/// - `expand_schemas`: 是否包含各工具的完整 JSON Schema 围栏块
///
/// 返回:
/// - 标准 Markdown 原文字符串
pub fn build_tab_markdown(
    snap: &SystemPromptSnapshot,
    tab: PromptViewerTab,
    expand_schemas: bool,
    lang: crate::i18n::UiLang,
) -> String {
    let en = crate::i18n::is_en(lang);
    let mut sections: Vec<String> = Vec::new();

    // 1. 概览表格（在「全部」页签置顶展示，复用 markdown/table.rs 原生表格渲染）
    if tab == PromptViewerTab::All {
        let frozen_status = if snap.frozen {
            if en {
                "Frozen (KV prefix locked)"
            } else {
                "已冻结（保 KV 前缀）"
            }
        } else if en {
            "Live preview before turn 1 (prefix unlocked)"
        } else {
            "首轮前实时预览（未锁定前缀）"
        };
        let instr = snap
            .instruction_file
            .as_deref()
            .map(|s| crate::i18n::localize_prompt_meta(s, lang))
            .unwrap_or_else(|| if en { "Not configured" } else { "未配置" }.to_string());
        let skills_summary = crate::i18n::localize_prompt_meta(&snap.skills_summary, lang);
        let overview = if en {
            format!(
                "## Overview · Session Prefix & Policy\n\n\
                 | Field | Current Value |\n\
                 | --- | --- |\n\
                 | Session & Status | `{}` · {} |\n\
                 | Model & Protocol | `{}` (`{}`) |\n\
                 | Execution / Tool Mode | `{}` / `{}` |\n\
                 | Static Prefix Estimate | **~{} tokens** (system prompt ~{} tok / {} chars + {} direct tools ~{} tok) |\n\
                 | Working Directory | `{}` |\n\
                 | Instruction File | `{}` |\n\
                 | Skills Policy | {} |",
                snap.session_id,
                frozen_status,
                snap.model_label,
                snap.api_protocol,
                snap.execution_mode,
                snap.tool_mode,
                snap.total_prefix_tokens(),
                snap.system_prompt_tokens,
                snap.system_prompt.chars().count(),
                snap.direct_tools.len(),
                snap.direct_tools_tokens,
                snap.cwd,
                instr,
                skills_summary,
            )
        } else {
            format!(
                "## 概览 · 会话前缀与策略配置\n\n\
                 | 项目 | 当前值 |\n\
                 | --- | --- |\n\
                 | 会话与状态 | `{}` · {} |\n\
                 | 模型与协议 | `{}` (`{}`) |\n\
                 | 执行 / 工具模式 | `{}` / `{}` |\n\
                 | 固定前缀估算 | **~{} tokens**（系统提示词 ~{} tok / {} 字符 + 顶层工具 {} 个 ~{} tok） |\n\
                 | 工作目录 | `{}` |\n\
                 | 指令文件 | `{}` |\n\
                 | Skills 策略 | {} |",
                snap.session_id,
                frozen_status,
                snap.model_label,
                snap.api_protocol,
                snap.execution_mode,
                snap.tool_mode,
                snap.total_prefix_tokens(),
                snap.system_prompt_tokens,
                snap.system_prompt.chars().count(),
                snap.direct_tools.len(),
                snap.direct_tools_tokens,
                snap.cwd,
                instr,
                skills_summary,
            )
        };
        sections.push(overview);
    }

    // 2. 静态系统提示词 + 运行期上下文增量消息
    if matches!(tab, PromptViewerTab::All | PromptViewerTab::SystemPrompt) {
        let formatted_prompt = format_prompt_body_as_markdown(&snap.system_prompt, en);
        let heading = if en {
            format!(
                "## Static System Prompt ({} chars · ~{} tok)\n\n{formatted_prompt}",
                snap.system_prompt.chars().count(),
                snap.system_prompt_tokens
            )
        } else {
            format!(
                "## 静态系统提示词（{} 字符 · ~{} tok）\n\n{formatted_prompt}",
                snap.system_prompt.chars().count(),
                snap.system_prompt_tokens
            )
        };
        sections.push(heading);
        if !snap.runtime_contexts.is_empty() {
            let mut rt_md = if en {
                format!(
                    "## Runtime Context Deltas ({} · appended at tail to preserve KV prefix)\n",
                    snap.runtime_contexts.len()
                )
            } else {
                format!(
                    "## 运行期上下文增量消息（{} 条 · 尾部追加保前缀）\n",
                    snap.runtime_contexts.len()
                )
            };
            for (idx, ctx) in snap.runtime_contexts.iter().enumerate() {
                if en {
                    rt_md.push_str(&format!("\n### Delta #{}\n\n", idx + 1));
                } else {
                    rt_md.push_str(&format!("\n### 增量 #{}\n\n", idx + 1));
                }
                rt_md.push_str(&fence_code_block("xml", ctx));
                rt_md.push('\n');
            }
            sections.push(rt_md.trim_end().to_string());
        }
    }

    // 3. 顶层直连工具定义（完整 Markdown 说明 + JSON 围栏语法着色 Schema）
    if matches!(tab, PromptViewerTab::All | PromptViewerTab::DirectTools) {
        let mut tools_md = if en {
            format!(
                "## Direct Tool Definitions ({} · sent every turn · ~{} tok total)\n",
                snap.direct_tools.len(),
                snap.direct_tools_tokens
            )
        } else {
            format!(
                "## 顶层直连工具定义（{} 个 · 随每轮请求发送 · 合计 ~{} tok）\n",
                snap.direct_tools.len(),
                snap.direct_tools_tokens
            )
        };
        if snap.direct_tools.is_empty() {
            tools_md.push_str(if en {
                "\n> No direct tools.\n"
            } else {
                "\n> 当前无顶层直连工具。\n"
            });
        } else {
            for (idx, tool) in snap.direct_tools.iter().enumerate() {
                append_tool_markdown_section(&mut tools_md, idx + 1, tool, expand_schemas, en);
            }
        }
        sections.push(tools_md.trim_end().to_string());
    }

    // 4. 延迟按需工具定义
    if matches!(tab, PromptViewerTab::All | PromptViewerTab::DeferredTools) {
        let unlocked_cnt = snap.deferred_tools.iter().filter(|t| t.unlocked).count();
        let mut def_md = if en {
            format!(
                "## Deferred On-Demand Tools ({} · {} unlocked · excluded from initial prefix)\n",
                snap.deferred_tools.len(),
                unlocked_cnt
            )
        } else {
            format!(
                "## 延迟按需工具定义（{} 个 · 本会话已解锁 {} 个 · 不占初始前缀）\n",
                snap.deferred_tools.len(),
                unlocked_cnt
            )
        };
        if snap.deferred_tools.is_empty() {
            def_md.push_str(if en {
                "\n> No deferred tools.\n"
            } else {
                "\n> 当前无延迟按需工具。\n"
            });
        } else {
            for (idx, tool) in snap.deferred_tools.iter().enumerate() {
                append_tool_markdown_section(&mut def_md, idx + 1, tool, expand_schemas, en);
            }
        }
        sections.push(def_md.trim_end().to_string());
    }

    sections.join("\n\n---\n\n")
}

fn append_tool_markdown_section(
    out: &mut String,
    ordinal: usize,
    tool: &ToolDefinitionSnapshot,
    expand_schemas: bool,
    en: bool,
) {
    let state_tag = if tool.direct {
        "direct"
    } else if tool.unlocked {
        if en {
            "deferred · unlocked"
        } else {
            "deferred · 已解锁"
        }
    } else if en {
        "deferred · locked"
    } else {
        "deferred · 未解锁"
    };
    out.push_str(&format!(
        "\n### {ordinal}. `{}`  ·  `{}` · {state_tag} · ~{} tok\n\n",
        tool.name, tool.namespace, tool.estimated_tokens
    ));
    out.push_str(&format_prompt_body_as_markdown(&tool.description, en));
    out.push_str("\n\n");
    if expand_schemas {
        out.push_str(&fence_code_block("json", &tool.parameters_json));
        out.push('\n');
    } else {
        let param_lines = tool.parameters_json.lines().count();
        if en {
            out.push_str(&format!(
                "> Parameters JSON Schema collapsed ({param_lines} lines, press `s` to expand)\n"
            ));
        } else {
            out.push_str(&format!(
                "> Parameters JSON Schema 已折叠（{param_lines} 行，按 `s` 展开）\n"
            ));
        }
    }
}

/// 将包含混合 Markdown 正文与 XML 容器块（`<sai_builtin_skills>` / `<available_skills>` /
/// `<instruction-file>` / `<runtime-context>` 等）的文本转为零丢字 Markdown：
/// - 普通正文与 `<instruction-file>` 内容按原生 Markdown 渲染；
/// - XML 容器区块自动以 `` ```xml `` 围栏包裹，避免被 `pulldown-cmark` 吞掉并获得完整 XML 语法着色。
fn format_prompt_body_as_markdown(raw: &str, en: bool) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 16);
    let mut idx = 0usize;
    let mut in_user_fence = false;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();

        // 1. 保留正文内部已有的围栏代码块（如指令文件或 Code Mode 工具说明中的代码示例）
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_user_fence = !in_user_fence;
            out.push(line.to_string());
            idx += 1;
            continue;
        }
        if in_user_fence {
            out.push(line.to_string());
            idx += 1;
            continue;
        }

        // 2. `<instruction-file path="...">...</instruction-file>` 解包为小标题 + 原生 Markdown 正文
        if trimmed.starts_with("<instruction-file") && trimmed.ends_with('>') {
            let path_label = extract_xml_attr(trimmed, "path").unwrap_or("instruction-file");
            if en {
                out.push(format!("### Instruction File `{path_label}`"));
            } else {
                out.push(format!("### 指令文件 `{path_label}`"));
            }
            out.push(String::new());
            idx += 1;
            while idx < lines.len() && lines[idx].trim() != "</instruction-file>" {
                out.push(lines[idx].to_string());
                idx += 1;
            }
            if idx < lines.len() {
                idx += 1;
            }
            out.push(String::new());
            continue;
        }

        // 3. 识别标准 XML 区块并包裹为 ```xml 围栏代码块，交给 `markdown/code.rs` 的 XML 词法着色器
        if let Some(closing_tag) = detect_xml_block_closing(trimmed) {
            let mut block = vec![line];
            idx += 1;
            while idx < lines.len() {
                let cur = lines[idx];
                block.push(cur);
                idx += 1;
                if cur.trim() == closing_tag {
                    break;
                }
            }
            out.push(fence_code_block("xml", &block.join("\n")));
            continue;
        }

        // 4. 其余零散裸 XML 标签行（排除 `<br>`）转为行内代码防被 pulldown-cmark HTML 过滤丢弃
        if trimmed.starts_with('<')
            && trimmed.ends_with('>')
            && !trimmed.eq_ignore_ascii_case("<br>")
            && !trimmed.eq_ignore_ascii_case("<br/>")
            && !trimmed.eq_ignore_ascii_case("<br />")
            && !trimmed.starts_with("http")
        {
            out.push(fence_code_block("xml", line));
            idx += 1;
            continue;
        }

        out.push(line.to_string());
        idx += 1;
    }

    out.join("\n")
}

fn detect_xml_block_closing(trimmed: &str) -> Option<&'static str> {
    if trimmed.starts_with("<sai_builtin_skills") && trimmed.ends_with('>') {
        Some("</sai_builtin_skills>")
    } else if trimmed.starts_with("<available_skills") && trimmed.ends_with('>') {
        Some("</available_skills>")
    } else if trimmed.starts_with("<runtime-context") && trimmed.ends_with('>') {
        Some("</runtime-context>")
    } else if trimmed.starts_with("<goal-context") && trimmed.ends_with('>') {
        Some("</goal-context>")
    } else if trimmed.starts_with("<jev-preselect") && trimmed.ends_with('>') {
        Some("</jev-preselect>")
    } else {
        None
    }
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let prefix = format!("{attr}=\"");
    let start = tag.find(&prefix)? + prefix.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

/// 使用动态反引号长度安全包裹围栏代码块，避免正文中偶发 ` ``` ` 提前闭合围栏。
fn fence_code_block(lang: &str, body: &str) -> String {
    let mut fence_len = 3usize;
    while body.contains(&"`".repeat(fence_len)) {
        fence_len += 1;
    }
    let fence = "`".repeat(fence_len);
    format!("{fence}{lang}\n{body}\n{fence}")
}
