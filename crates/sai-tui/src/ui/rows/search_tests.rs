//! 【终端】【探索交互】验证分组边界、展开明细、结果链接和窄屏布局。

use super::{MdCache, RenderRow, RowAction, ToolLabelStyle, build_body};
use crate::theme::{self, ThemePreset};
use crate::transcript::Transcript;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

/// 【终端】【结果文本】接收视觉行 row，返回去除样式的文本。
fn text(row: &RenderRow) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// 【终端】【探索分组】无参数，核对连续文件操作折叠、跨目录结果点击及网页边界，无返回值。
#[test]
fn mixed_group_preserves_scoped_links_and_child_expansion() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut transcript = Transcript::new();
    let mut ids = Vec::new();
    // 1. 同一目录下混合四种操作，网页搜索独立显示
    for (name, kind, input, output) in [
        (
            "read",
            "read",
            json!({"path":"src/main.rs"}),
            "1: fn main() {}",
        ),
        (
            "find",
            "search",
            json!({"path":"src", "pattern":"*.rs"}),
            "ui/view.rs",
        ),
        ("ls", "read", json!({"path":"src"}), "ui/\nmain.rs"),
        (
            "grep",
            "search",
            json!({"path":"src", "pattern":"任务"}),
            "src/ui/view.rs:12:任务详情",
        ),
        (
            "web_search",
            "search",
            json!({"query":"Rust"}),
            r#"{"results":[{"title":"Rust 文档","url":"https://doc.rust-lang.org/"}]}"#,
        ),
    ] {
        ids.push(transcript.upsert_tool(
            name.into(),
            Some(name.into()),
            Some(name.into()),
            Some(kind.into()),
            Some("completed".into()),
            Some(input),
            Some(output.into()),
            vec![],
        ));
    }
    let render = |tr: &Transcript, width, lang| {
        build_body(tr, &[], width, false, 0, lang, &mut MdCache::new()).rows
    };
    let rows = render(&transcript, 90, ToolLabelStyle::Zh);
    assert!(matches!(rows[0].action, RowAction::ToggleReadGroup));
    assert!(text(&rows[0]).contains("探索 main.rs *.rs src 任务"));
    assert!(
        rows.iter()
            .any(|r| r.entry_id == ids[4] && text(r).contains("1 条结果"))
    );
    // 2. 展开时目录和文件使用各自的路径基准，缩进后点击目标不变
    transcript.toggle_read_group(ids[0]);
    for &id in &ids[1..] {
        transcript.set_entry_expanded(id, true);
    }
    let rows = render(&transcript, 90, ToolLabelStyle::Zh);
    assert!(text(&rows[0]).contains("4 项操作"));
    for label in ["查找文件", "列出目录", "搜索内容", "网页搜索"] {
        assert!(rows.iter().any(|row| text(row).contains(label)), "{label}");
    }
    for (index, expected) in [
        (1, "src/ui/view.rs"),
        (2, "src/main.rs"),
        (3, "src/ui/view.rs"),
    ] {
        // 【终端】【链接校验】本地文件按平台路径组件比较，兼容 Windows 的目录分隔符
        let path = std::path::Path::new(expected);
        assert!(
            rows.iter().any(|r| r.entry_id == ids[index]
                && r.links
                    .iter()
                    .any(|(_, _, target)| std::path::Path::new(target) == path)),
            "{expected}"
        );
    }
    assert!(rows.iter().any(|r| {
        r.entry_id == ids[4]
            && r.links
                .iter()
                .any(|(_, _, target)| target == "https://doc.rust-lang.org/")
    }));
    // 3. 窄屏切换语言后整组收起，再展开仍保留子项
    let narrow = render(&transcript, 32, ToolLabelStyle::Semantic);
    for row in &narrow {
        assert!(text(row).width() <= 32, "{}", text(row));
    }
    assert!(text(&narrow[0]).contains("4 actions"));
    transcript.toggle_read_group(ids[0]);
    assert!(
        !render(&transcript, 90, ToolLabelStyle::Zh)
            .iter()
            .any(|row| row.entry_id == ids[3])
    );
    transcript.toggle_read_group(ids[0]);
    assert!(
        render(&transcript, 90, ToolLabelStyle::Zh)
            .iter()
            .any(|row| text(row).contains("任务详情"))
    );
}
