//! 【终端启动】【回放测试】对照完整时间线验证底部优先绘制和交互时的完整排版。

use super::*;
use crossterm::event::KeyEvent;

/// 【终端启动】【历史样本】无参数，返回足以触发分批预排的多回合时间线。
fn history() -> Transcript {
    let mut tr = Transcript::new();
    tr.session_id = Some("sample".into());
    for n in 0..160 {
        tr.push_user(format!("第 {n} 轮提问"), vec![]);
        tr.append_assistant(&format!("### 第 {n} 轮回复\n\n内容 `code`\n\n尾行"));
    }
    tr
}

/// 【终端启动】【绘制样本】用 cache 在跟随或定位模式 follow 绘制 tr，返回当前排版。
fn draw(tr: &Transcript, cache: &mut MdCache, follow: bool) -> BuiltBody {
    build_following(
        tr,
        &[],
        60,
        30,
        false,
        0,
        ToolLabelStyle::default(),
        cache,
        follow,
    )
}

/// 【终端启动】【回放一致性】无参数，对照可见行、复制内容和最终全量行号，并检查分批调度，无返回值。
#[test]
fn initial_tail_matches_full_layout_and_warmup_finishes() {
    let tr = history();
    let full = draw(&tr, &mut MdCache::new(), false);
    let mut cache = MdCache::new();
    cache.request_resume(&tr);
    let tail = draw(&tr, &mut cache, true);
    assert!(tail.rows.len() > 30 && tail.rows.len() < full.rows.len());
    for (a, b) in tail.rows.iter().rev().zip(full.rows.iter().rev()).take(30) {
        assert_eq!(a.entry_id, b.entry_id);
        assert_eq!(a.spans, b.spans);
        assert_eq!(a.links, b.links);
        assert_eq!(a.action, b.action);
        assert_eq!(a.copy_meta.content_left, b.copy_meta.content_left);
        assert_eq!(a.copy_meta.join_previous, b.copy_meta.join_previous);
        assert_eq!(a.copy_meta.wrap_trailing_ws, b.copy_meta.wrap_trailing_ws);
    }
    assert!(cache.warming_history());
    assert!(!cache.warm_history(&tr));
    for _ in 0..tr.entries.len() {
        if cache.warm_history(&tr) {
            break;
        }
    }
    assert!(!cache.warming_history());
    let final_body = draw(&tr, &mut cache, true);
    assert_eq!(full.entry_starts, final_body.entry_starts);
    assert_eq!(full.rows.len(), final_body.rows.len());
}

/// 【终端启动】【坐标准确性】无参数，验证输入不打断预排，而滚动、跳转和切换会话不会误用局部行号，无返回值。
#[test]
fn interaction_or_changed_session_restores_full_row_map() {
    let mut tr = history();
    let mut cache = MdCache::new();
    cache.request_resume(&tr);
    draw(&tr, &mut cache, true);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    assert!(!cache.finish_before_input(&key(KeyCode::Char('x'))));
    assert!(cache.finish_before_input(&key(KeyCode::PageUp)));
    let first = tr.entries[0].id;
    assert_eq!(draw(&tr, &mut cache, true).entry_starts[&first], 0);
    cache.request_resume(&tr);
    assert_eq!(draw(&tr, &mut cache, false).entry_starts[&first], 0);
    cache.request_resume(&tr);
    tr.session_id = Some("other".into());
    assert_eq!(draw(&tr, &mut cache, true).entry_starts[&first], 0);
    assert!(!cache.warming_history());
}
