use super::*;

/// 【渲染缓存】【思考预览】无参数，验证预览、展开、收起与等长更新时的折行窗口，无返回值。
#[test]
fn thought_preview_keeps_only_visible_tail() {
    let mut cache = MdCache::new();
    let text = "1234\n\nabc def ghi\n尾行";
    let (hidden, preview) = cache.wrap_thought(1, text, 4, 2);
    assert_eq!(hidden, 4);
    assert_eq!(preview.len(), 2);
    assert_eq!(preview[0].text, "ghi");
    assert!(preview[0].join_previous);
    assert!(!preview[1].join_previous);
    let (hidden, all) = cache.wrap_thought(1, text, 4, usize::MAX);
    assert_eq!((hidden, all.len()), (0, 6));
    assert_eq!(all[1].text, "");
    assert_eq!(all[2].wrap_trailing_ws.as_str(), " ");
    let (hidden, preview) = cache.wrap_thought(1, text, 4, 1);
    assert_eq!((hidden, preview.len()), (5, 1));
    let (_, preview) = cache.wrap_thought(1, &text.replace("尾行", "更新"), 4, 1);
    assert_eq!(preview[0].text, "更新");
    let (hidden, preview) = cache.wrap_thought(1, &"a".repeat(40_000), 4, 3);
    assert_eq!((hidden, preview.len()), (9997, 3));
    assert_eq!(cache.thoughts.len(), 1);
    assert_eq!(cache.thoughts.values().next().unwrap().value.lines.len(), 3);
}

#[test]
fn lru_evicts_oldest_without_clearing_hot_entries() {
    let mut cache = MdCache::new();
    // 填充超过容量并持续访问第 1 条热点，验证不会触发全量清空悬崖
    let hot = cache.render(0, "hello", 80);
    for i in 0..(MD_CACHE_MAX + 32) {
        let _ = cache.render(i as u64, "hello", 80);
        if i % 10 == 0 {
            let _ = cache.render(0, "hello", 80);
        }
    }
    assert!(cache.entries.usage().0 <= MD_CACHE_MAX);
    assert!(Arc::ptr_eq(&hot, &cache.render(0, "hello", 80)));
}

/// 【渲染缓存】【预览预算】未达到条数上限时也需按实际分行容量淘汰最旧的文件。
#[test]
fn file_cache_bounds_line_storage() {
    let root = std::env::temp_dir().join(format!("sai-preview-{:x}", rand::random::<u64>()));
    std::fs::create_dir(&root).unwrap();
    let mut cache = MdCache::new();
    let content = "x".repeat(1024 * 1024);
    for n in 0..10 {
        let path = root.join(n.to_string());
        std::fs::write(&path, &content).unwrap();
        let lines = cache.read_local_file(path.to_str().unwrap()).unwrap();
        assert_eq!(lines[0], content);
    }
    assert!(
        !cache
            .read_files
            .contains_key(root.join("0").to_str().unwrap())
    );
    assert!(
        cache
            .read_files
            .contains_key(root.join("9").to_str().unwrap())
    );
    assert!(cache.read_files.values().map(|f| f.bytes).sum::<usize>() <= FILE_CACHE_BUDGET);
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn detects_equal_length_content_change_and_file_mtime_change() {
    let mut cache = MdCache::new();
    let td1 = ToolDiff {
        path: "a.rs".into(),
        old_text: "aaa".into(),
        new_text: "bbb".into(),
    };
    let d1 = cache.compute_diff(1, 0, &td1);
    let td2 = ToolDiff {
        path: "a.rs".into(),
        old_text: "aaa".into(),
        new_text: "ccc".into(),
    };
    let d2 = cache.compute_diff(1, 0, &td2);
    assert!(!Arc::ptr_eq(&d1, &d2));

    let path = std::env::temp_dir().join(format!(
        "agy_tui_cache_file_{}_{}.txt",
        std::process::id(),
        rand::random::<u32>()
    ));
    std::fs::write(&path, "line1\n").unwrap();
    let pstr = path.to_string_lossy().into_owned();
    let first = cache.read_local_file(&pstr).unwrap();
    assert_eq!(first.as_slice(), &["line1".to_string()]);

    std::fs::write(&path, "line1-updated\nline2\n").unwrap();
    let second = cache.read_local_file(&pstr).unwrap();
    assert_eq!(second.len(), 2);
    let _ = std::fs::remove_file(&path);
}

/// 【渲染缓存】【预算淘汰】无参数，验证访问顺序、替换扣账、超大项直通与显式失效，无返回值。
#[test]
fn byte_limit_preserves_hot_entries_and_bypasses_oversized_updates() {
    let mut cache = Budget::new(20, 10, String::len);
    let first = cache.get_or_build(1, 0, || "a".repeat(4));
    let cold = cache.get_or_build(2, 0, || "b".repeat(4));
    assert!(Arc::ptr_eq(
        &first,
        &cache.get_or_build(1, 0, || unreachable!())
    ));
    let other = cache.get_or_build(3, 0, || "c".repeat(6));
    assert_eq!(cache.usage(), (2, 10));
    assert_eq!(Arc::strong_count(&cold), 1);
    assert_eq!(Arc::strong_count(&first), 2);
    let replacement = cache.get_or_build(3, 1, || "d".repeat(2));
    assert_eq!(cache.usage(), (2, 6));
    assert_eq!(Arc::strong_count(&other), 1);
    let huge = cache.get_or_build(3, 2, || "e".repeat(11));
    assert_eq!(huge.len(), 11);
    assert_eq!(Arc::strong_count(&huge), 1);
    assert_eq!(Arc::strong_count(&replacement), 1);
    assert_eq!(cache.usage(), (1, 4));
    cache.remove(&1);
    assert_eq!(cache.usage(), (0, 0));
}

/// 【渲染缓存】【顺序访问】无参数，验证超过预算的长历史仍在下一帧复用已缓存部分，无返回值。
#[test]
fn long_history_does_not_flush_itself_on_every_frame() {
    let mut cache = Budget::new(3, 10, String::len);
    let mut builds = 0;
    for _ in 0..3 {
        cache.begin_frame();
        for id in 0..8 {
            let _ = cache.get_or_build(id, 0, || {
                builds += 1;
                "x".repeat(4)
            });
        }
        assert_eq!(cache.usage(), (2, 8));
    }
    assert_eq!(builds, 8 + 2 * 6);
    cache.begin_frame();
    let _ = cache.get_or_build(9, 0, || "y".repeat(10));
    assert_eq!(cache.usage(), (1, 10));
}

/// 【渲染缓存】【排版失效】无参数，验证内容、宽度、主题、作用域和预览模式的失效范围，无返回值。
#[test]
fn markdown_keeps_one_layout_per_scoped_entry() {
    let mut cache = MdCache::new();
    let body = "# hello\n\n`example`";
    cache.set_scope(Some("first"), None);
    let first = cache.render(7, body, 40);
    assert!(Arc::ptr_eq(&first, &cache.render(7, body, 40)));
    let changed = cache.render(7, "# world\n\n`example`", 40);
    assert!(!Arc::ptr_eq(&first, &changed));
    let wide = cache.render(7, "# world\n\n`example`", 80);
    assert!(!Arc::ptr_eq(&wide, &changed));
    assert_eq!(cache.entries.usage(), (1, footprint::markdown(&wide)));
    assert_ne!(
        markdown_fingerprint(body, 40, 1),
        markdown_fingerprint(body, 40, 2)
    );
    cache.set_scope(Some("second"), None);
    let other = cache.render(7, body, 40);
    assert_eq!(cache.entries.usage().0, 2);
    cache.set_source(7, markdown::preview::DOCUMENT, true);
    assert_eq!(cache.entries.usage(), (1, footprint::markdown(&wide)));
    let source = cache.render(7, body, 40);
    assert!(!Arc::ptr_eq(&other, &source));
    assert!(source.cards[0].showing_source);
    cache.set_source(7, markdown::preview::DOCUMENT, false);
    assert_eq!(cache.entries.usage().0, 1);
}

/// 【渲染缓存】【超大结果】无参数，验证 Markdown 和 Diff 单项超出预算时仍完整返回但不保留，无返回值。
#[test]
fn oversize_markdown_and_diff_are_delivered_without_residency() {
    let mut cache = MdCache::new();
    cache.entries = Budget::new(MD_CACHE_MAX, 1, footprint::markdown);
    cache.diffs = Budget::new(DIFF_CACHE_MAX, 1, footprint::diff);
    let md = cache.render(7, "# example", 60);
    assert!(!md.lines.is_empty());
    assert_eq!(cache.entries.usage(), (0, 0));
    let td = ToolDiff {
        path: "file".into(),
        old_text: "old\n".into(),
        new_text: "new\n".into(),
    };
    let diff = cache.compute_diff(8, 0, &td);
    assert_eq!((diff.removed, diff.added), (1, 1));
    assert_eq!(cache.diffs.usage(), (0, 0));
    cache.diffs = Budget::new(DIFF_CACHE_MAX, footprint::diff(&diff), footprint::diff);
    let shared = cache.compute_diff(8, 0, &td);
    assert!(Arc::ptr_eq(&shared, &cache.compute_diff(8, 0, &td)));
    let _ = cache.compute_diff(9, 0, &td);
    assert_eq!(Arc::strong_count(&shared), 1);
    assert_eq!(cache.diffs.usage(), (1, footprint::diff(&diff)));
}

/// 【渲染缓存】【嵌套容量】无参数，验证行内预留空间、链接、软折行空白、图像与预览源码均计入预算，无返回值。
#[test]
fn markdown_counts_owned_buffers_and_shared_media() {
    use crate::linebreak::SoftWrapSpace;
    use crate::markdown::inline::InlinePlacementRef;
    use crate::term_image::ImageSource;
    let mut md = markdown::preview::render("# example", 60, &HashSet::new());
    let before = footprint::markdown(&md);
    let line = md.lines.last_mut().unwrap();
    line.lead
        .push(ratatui::text::Span::raw(String::with_capacity(2048)));
    line.folded.links.push((0, 1, String::with_capacity(1024)));
    line.folded.wrap_trailing_ws = SoftWrapSpace::Custom(" ".repeat(32));
    line.folded.graphics.push(InlinePlacementRef {
        kind_label: "test",
        col_start: 0,
        cols: 1,
        rows: 1,
        content_hash: 0,
        source: ImageSource::Base64 {
            mime_type: "image/png".into(),
            data: Arc::from("x".repeat(4096)),
            path: None,
        },
    });
    md.cards[0].source = Arc::from("y".repeat(8192));
    assert!(
        footprint::markdown(&md) >= before + 2048 + 1024 + 32 + 4096 + 8192 - "# example".len()
    );
}
