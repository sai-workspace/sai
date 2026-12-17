//! 【长程目标】【TUI 轮次分隔横幅】在每次 Goal 自动续跑回合起点绘制单行章节横幅，
//! 直观标示当前轮次号、累计 Token/预算消耗、推进耗时与精简目标摘要，并按终端宽度自适应截断。

use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::sanitize;
use crate::theme;
use crate::transcript::format_short;

use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 构建单条 Goal 自动续跑回合起点的 TUI 横幅渲染行。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `round`: 当前目标的 1-based 推进轮次号
/// - `objective`: 当前目标正文
/// - `tokens_used`: 本轮开始前累计消耗 Token 数
/// - `token_budget`: 可选的 Token 预算上限
/// - `time_used_seconds`: 本轮开始前累计推进秒数
/// - `width`: 正文区可用列宽
/// - `tool_labels`: 中英文语义标签风格
/// - `out`: 目标渲染行缓冲
#[allow(clippy::too_many_arguments)]
pub(super) fn build_goal_turn(
    entry_id: u64,
    round: u32,
    objective: &str,
    tokens_used: u64,
    token_budget: Option<u64>,
    time_used_seconds: u64,
    width: u16,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let is_en = matches!(tool_labels, ToolLabelStyle::Semantic);
    let max_w = usize::from(width.max(12));

    // 1. 组装核心轮次标题（`目标 · 第 N 轮` / `Goal · Round N`）
    let lead = "── ";
    let glyph = "◈ ";
    let title = if is_en {
        format!("Goal · Round {round}")
    } else {
        format!("目标 · 第 {round} 轮")
    };
    let mut spans = vec![
        Span::styled(lead, theme::faint()),
        Span::styled(glyph, theme::accent_bold()),
        Span::styled(title.clone(), theme::accent_bold()),
    ];
    let mut used = lead.width() + glyph.width() + title.width();

    // 2. 附加本轮开始前的累计用量与推进耗时（第 1 轮尚未产生消耗时保持极简）
    let meta = format_goal_meta(tokens_used, token_budget, time_used_seconds);
    if !meta.is_empty() && used + 3 + meta.width() + 3 <= max_w {
        spans.push(Span::styled(" · ", theme::faint()));
        spans.push(Span::styled(meta.clone(), theme::dim()));
        used += 3 + meta.width();
    }

    // 3. 剩余宽度充足时追加单行精简目标摘要，窄屏自动省略避免换行破坏章节分隔感
    let clean_obj = sanitize::sanitize_inline(objective.trim());
    let reserve_tail = 4usize;
    if !clean_obj.is_empty() && max_w > used + 3 + 8 + reserve_tail {
        let obj_room = max_w - used - 3 - reserve_tail;
        let shown = linebreak::clip(&clean_obj, obj_room as u16);
        if !shown.is_empty() {
            spans.push(Span::styled(" · ", theme::faint()));
            used += 3 + shown.width();
            spans.push(Span::styled(shown, theme::faint()));
        }
    }

    // 4. 右侧填充水平细线至阅读列右端，形成清晰的轮次分界线
    if max_w > used + 2 {
        let rule_len = max_w - used - 1;
        spans.push(Span::styled(
            format!(" {}", "─".repeat(rule_len)),
            theme::faint(),
        ));
    }

    out.push(RenderRow {
        entry_id,
        spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::None,
        copy_meta: RowCopyMeta::decorative_line(0),
    });
}

/// 格式化目标累计 Token 用量、预算与墙钟耗时短文本（均为 0 时返回空串）。
///
/// 参数:
/// - `tokens_used`: 已消耗 Token 数
/// - `token_budget`: 可选 Token 预算上限
/// - `time_used_seconds`: 累计墙钟秒数
///
/// 返回:
/// - 紧凑元信息短串（如 `42.0k/200k · 1m 24s`）
fn format_goal_meta(tokens_used: u64, token_budget: Option<u64>, time_used_seconds: u64) -> String {
    let mut parts = Vec::new();
    match (tokens_used > 0, token_budget) {
        (true, Some(budget)) => {
            parts.push(format!(
                "{}/{}",
                format_short(tokens_used),
                format_short(budget)
            ));
        }
        (true, None) => {
            parts.push(format!("{} tok", format_short(tokens_used)));
        }
        (false, Some(budget)) => {
            parts.push(format!("0/{}", format_short(budget)));
        }
        (false, None) => {}
    }
    if time_used_seconds > 0 {
        parts.push(format_goal_elapsed(time_used_seconds));
    }
    parts.join(" · ")
}

/// 将累计秒数格式化为紧凑时长文案（如 `45s`、`1m 24s`、`2h 05m`）。
fn format_goal_elapsed(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h {m:02}m")
    } else if secs >= 60 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s}s")
        }
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::{AcpEvent, SessionUpdate};
    use crate::app::App;
    use crate::i18n::UiLang;
    use crate::theme::{self, ThemePreset};
    use crate::transcript::EntryKind;

    fn screen_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in 0..area.height {
            let mut x = 0;
            while x < area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn goal_turn_marker_renders_bilingual_banners_and_seals_previous_async_round() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/sai-goal-turn".into(), None, true, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-goal-turn".into());

        // 1. 第 1 轮 Goal 启动并产出思考与正文，尚未触发 500ms 静默超时即迎来第 2 轮
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-goal-turn".into(),
            update: SessionUpdate::GoalTurnStarted {
                round: 1,
                objective: "Run full regression suite".into(),
                tokens_used: 0,
                token_budget: Some(200_000),
                time_used_seconds: 0,
            },
        });
        assert!(
            app.async_turn_last_event.is_some(),
            "GoalTurnStarted 应立即开启新一轮异步计时"
        );
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-goal-turn".into(),
            update: SessionUpdate::AgentThoughtChunk("Inspecting files".into()),
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-goal-turn".into(),
            update: SessionUpdate::AgentMessageChunk("Round 1 done.".into()),
        });

        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-goal-turn".into(),
            update: SessionUpdate::GoalTurnStarted {
                round: 2,
                objective: "Run full regression suite".into(),
                tokens_used: 42_000,
                token_budget: Some(200_000),
                time_used_seconds: 84,
            },
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-goal-turn".into(),
            update: SessionUpdate::AgentMessageChunk("Round 2 progressing.".into()),
        });

        // 2. 验证第 1 轮已在第 2 轮到来前自动封口，且两轮 GoalTurn 各自独立存在
        let done_count = app
            .transcript
            .entries
            .iter()
            .filter(|e| matches!(e.kind, EntryKind::Assistant { done_line: Some(_) }))
            .count();
        assert_eq!(
            done_count, 1,
            "第 2 轮开始时应自动结算第 1 轮并补写 ▣ 结束行"
        );

        let mut term = Terminal::new(TestBackend::new(110, 32)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let zh_view = screen_text(&term);
        assert!(
            zh_view.contains("◈ 目标 · 第 1 轮")
                && zh_view.contains("◈ 目标 · 第 2 轮 · 42.0k/200.0k · 1m 24s"),
            "中文视图应完整渲染两轮 Goal 横幅与累计用量/时长:\n{zh_view}"
        );

        // 3. 切换英文界面后横幅同步本地化且无中文残留
        app.tool_labels = UiLang::Semantic;
        term.draw(|f| app.render(f)).unwrap();
        let en_view = screen_text(&term);
        assert!(
            en_view.contains("◈ Goal · Round 1")
                && en_view.contains("◈ Goal · Round 2 · 42.0k/200.0k · 1m 24s"),
            "英文视图应渲染本地化 Goal Round 横幅:\n{en_view}"
        );
    }
}
