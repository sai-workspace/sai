//! 【上下文自管理】【持久化回归】验证一条批次的写入、故障恢复和分叉隔离。

use super::agent::{BuiltinSession, hooks::ExecutionMode};
use super::ai::{ThinkingLevel, WireApi};
use super::session::{
    SessionEntry, SessionEntryKind as Kind, SessionTree,
    freehand::{
        projection::project_branch_entries,
        turn_end::{candidate_tree, commit_freehand_turn_end},
    },
    jsonl_store::JsonlSessionStore as Store,
};
use super::tests_freehand::user_msg;
use super::tests_freehand_compaction::test_runtime;
use super::tests_freehand_ranges::{add, apply, history, result, run};
use super::tests_prefix_cache_helpers::{make_model, temp_dir};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use tokio::sync::watch;

/// 【上下文自管理】【构造批次】在 tree 副本执行 args，返回直接衔接原分支的单条批次。
fn pending(tree: &SessionTree, args: Value) -> SessionEntry {
    let mut draft = tree.clone();
    let (collector, out) = run(&mut draft, args);
    assert!(!out.is_error, "{}", out.display_output);
    let receipt = result(&mut draft, &collector, out);
    candidate_tree(&draft, &collector, &[receipt], 272_000, 500)
        .unwrap()
        .entries
        .pop()
        .unwrap()
}

/// 【上下文自管理】【写入故障】向 path 对应的临时文件追加 bytes，模拟意外中断或重复写入，无返回值。
fn append_bytes(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

/// 【上下文自管理】【版本兼容】无参数，验证旧会话编号迁移、升级标志、同批次去重和不支持的版本拒读，无返回值。
#[test]
fn old_sessions_upgrade_once_and_retries_are_idempotent() {
    let dir = temp_dir("freehand-upgrade");
    let store = Store::new(dir.clone());
    let mut old = history();
    for e in &mut old.entries {
        e.ctx = None;
    }
    let path = store.create(&old).unwrap();
    let before = Store::load_file(&path).unwrap();
    let (_, out) = run(&mut before.clone(), json!({"ops":[{"op":"inspect"}]}));
    assert!(
        out.display_output
            .contains(&format!("#1  {}", old.entries[0].id))
    );
    assert_eq!(before.model_messages(), old.build_context().messages);
    let batch = pending(
        &before,
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"first"},{"op":"drop","ids":["3"]}]}),
    );
    assert_eq!(batch.parent_id, before.leaf_id);
    assert!(store.append(&path, &batch).is_err());
    store.append_batch(&path, &before, &batch).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(after.lines().count(), before.entries.len() + 2);
    assert_eq!(
        serde_json::from_str::<Value>(after.lines().next().unwrap()).unwrap()["version"],
        "4-freehand"
    );
    store.append_batch(&path, &before, &batch).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), after);
    let mut conflicting = batch.clone();
    conflicting.batch.as_mut().unwrap().operations += 1;
    assert!(store.append_batch(&path, &before, &conflicting).is_err());
    append_bytes(
        &path,
        format!("{}\n", serde_json::to_string(&batch).unwrap()).as_bytes(),
    );
    let restored = store.load(&before.header.id, None).unwrap().1;
    assert_eq!(restored.entries.len(), before.entries.len() + 1);
    assert_eq!(restored.entries[0].ctx.as_ref().unwrap().version, 0);
    assert_eq!(project_branch_entries(&restored)[0].entry_id, "s1");
    assert!(
        !serde_json::to_string(&restored.model_messages())
            .unwrap()
            .contains("two_response")
    );
    fs::write(&path, after.replacen("4-freehand", "future-version", 1)).unwrap();
    assert!(Store::load_file(&path).is_err());
    fs::remove_dir_all(dir).unwrap();
}

/// 【上下文自管理】【截断尾行】无参数，验证不完整 UTF-8 和缺少换行的批次不发布，修复后支持再次提交，无返回值。
#[test]
fn incomplete_last_record_is_repaired_before_any_further_append() {
    let dir = temp_dir("freehand-tail");
    let store = Store::new(dir.clone());
    let mut tree = history();
    apply(&mut tree, json!({"ops":[{"op":"drop","ids":["1"]}]}));
    let batch = pending(
        &tree,
        json!({"ops":[{"op":"handoff","text":"已核对，保留后文","keep_from":"5"}]}),
    );
    let path = store.create(&tree).unwrap();
    let prefix = fs::read(&path).unwrap();
    let line = serde_json::to_vec(&batch).unwrap();
    let mid_utf8 = line.iter().position(|v| !v.is_ascii()).unwrap() + 1;
    for length in [1, mid_utf8, line.len() - 1, line.len()] {
        fs::write(&path, &prefix).unwrap();
        append_bytes(&path, &line[..length]);
        assert_eq!(
            Store::load_file(&path).unwrap().model_messages(),
            tree.model_messages()
        );
        store.append_batch(&path, &tree, &batch).unwrap();
        let restored = Store::load_file(&path).unwrap();
        let wire = serde_json::to_string(&restored.model_messages()).unwrap();
        assert!(wire.contains("已核对，保留后文") && wire.contains("three_response"));
        assert!(!wire.contains("two_response") && !wire.contains("keep_from"));
        assert_eq!(restored.leaf_id.as_ref(), Some(&batch.id));
        assert_eq!(
            fs::metadata(&path).unwrap().len() as usize,
            prefix.len() + line.len() + 1
        );
    }
    append_bytes(&path, b"{\"parentId\":");
    let mut repaired = Store::load_file(&path).unwrap();
    let next = repaired.append_model_message(user_msg("new request"), true, None);
    store.append(&path, &next).unwrap();
    assert_eq!(
        Store::load_file(&path).unwrap().model_messages(),
        repaired.model_messages()
    );
    fs::remove_dir_all(dir).unwrap();
}

/// 【上下文自管理】【分叉】无参数，验证同一批次只作用于可达父链，分叉恢复后仍可按原始、短编号和摘要编号召回，无返回值。
#[test]
fn branch_and_fork_keep_exact_ids_and_sources() {
    let dir = temp_dir("freehand-fork");
    let store = Store::new(dir.clone());
    let mut tree = history();
    let base = tree.leaf_id.clone().unwrap();
    let raw = tree.entries[0].id.clone();
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"on branch A"},{"op":"drop","ids":["3"]}]}),
    );
    let leaf = tree.leaf_id.clone().unwrap();
    let expected = tree.model_messages();
    tree.navigate_to(&base).unwrap();
    let (_, out) = run(
        &mut tree.clone(),
        json!({"ops":[{"op":"recall","ids":["s1"]}]}),
    );
    assert!(out.is_error);
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"on branch B"}]}),
    );
    assert_eq!(project_branch_entries(&tree)[0].entry_id, "s2");
    assert!(
        serde_json::to_string(&tree.model_messages())
            .unwrap()
            .contains("two_response")
    );
    tree.navigate_to(&leaf).unwrap();
    let restored = Store::load_file(&store.create(&tree).unwrap()).unwrap();
    let fork = restored.fork_from(None, "/fork".into()).unwrap();
    assert_ne!(fork.header.id, tree.header.id);
    assert_eq!(fork.entries.last().unwrap().id, leaf);
    assert!(
        fork.entries
            .iter()
            .all(|e| !matches!(e.kind, Kind::Leaf { .. }))
    );
    let fork = Store::load_file(&store.create(&fork).unwrap()).unwrap();
    assert_eq!(fork.model_messages(), expected);
    assert_eq!(
        project_branch_entries(&fork)[0].sources,
        [raw.clone(), tree.entries[1].id.clone()]
    );
    for id in [raw, "1".into(), "s1".into()] {
        let (_, out) = run(
            &mut fork.clone(),
            json!({"ops":[{"op":"recall","ids":[id]}]}),
        );
        assert!(!out.is_error && out.display_output.contains("\none\n"));
    }
    let replay = format!("{:?}", fork.replay_updates());
    assert!(replay.contains("two_response") && !replay.contains("[ctx:"));
    fs::remove_dir_all(dir).unwrap();
}

/// 【上下文自管理】【提交边界】无参数，验证取消、禁用、磁盘失败、并发追加和成功发布之间的界限，无返回值。
#[tokio::test]
async fn publication_waits_for_a_checked_commit_and_respects_cancellation() {
    let dir = temp_dir("freehand-publish");
    let store = Store::new(dir.clone());
    let mut runtime = test_runtime(&dir);
    runtime.store = Some(store.clone());
    let before = history();
    let mut draft = before.clone();
    let (mut collector, out) = run(
        &mut draft,
        json!({"ops":[{"op":"drop","ids":["1"]},{"op":"shorten","ids":["4"],"text":"compact"}]}),
    );
    let receipts = [result(&mut draft, &collector, out)];
    collector.pending = Some(std::sync::Arc::new(draft));
    let sid = before.header.id.clone();
    let model = make_model(
        "test",
        "test",
        WireApi::AnthropicMessages,
        "https://example.invalid",
    );
    let mut session = BuiltinSession::with_mode(
        before.clone(),
        None,
        "/tmp".into(),
        model,
        ThinkingLevel::Off,
        ExecutionMode::Yolo,
    );
    let (tx, rx) = watch::channel(false);
    let commit = |s: &mut BuiltinSession| {
        commit_freehand_turn_end(&runtime, s, &sid, &collector, &receipts, 500, &rx)
    };
    // 1. 【上下文自管理】【取消与禁用】空文件路径和不存在的持久化文件也不可降级为临时提交
    assert!(commit(&mut session).unwrap_err().contains("disabled"));
    session.freehand.enabled = true;
    tx.send(true).unwrap();
    assert!(commit(&mut session).unwrap_err().contains("cancelled"));
    tx.send(false).unwrap();
    assert!(
        commit(&mut session)
            .unwrap_err()
            .contains("persistence_error")
    );
    session.file_path = Some(dir.join("missing.jsonl"));
    assert!(
        commit(&mut session)
            .unwrap_err()
            .contains("persistence_error")
    );
    // 2. 【上下文自管理】【并发变更】另一写入者已追加用户消息，失败不能改动新分支或发布旧批次
    let mut concurrent = before.clone();
    add(&mut concurrent, user_msg("interrupted"));
    let path = store.create(&concurrent).unwrap();
    session.file_path = Some(path.clone());
    assert!(
        commit(&mut session)
            .unwrap_err()
            .contains("persistence_error")
    );
    assert_eq!(
        Store::load_file(&path).unwrap().model_messages(),
        concurrent.model_messages()
    );
    assert_eq!(session.tree.model_messages(), before.model_messages());
    // 3. 【上下文自管理】【成功提交】同一份待提交状态在健康存储中仅生效一次
    Store::create_at_path(&path, &before).unwrap();
    let title = session.tree.append(Kind::SessionInfo {
        title: "new automatic title".into(),
        source: Some(super::session::SessionTitleSource::Auto),
    });
    store.append(&path, &title).unwrap();
    assert!(commit(&mut session).unwrap().is_some());
    let restored = Store::load_file(&path).unwrap();
    assert_eq!(restored.derived_title(), "new automatic title");
    assert_eq!(session.tree.derived_title(), restored.derived_title());
    assert_eq!(
        Store::load_file(&path).unwrap().model_messages(),
        session.tree.model_messages()
    );
    let wire = serde_json::to_string(&session.tree.model_messages()).unwrap();
    assert!(
        !wire.contains("edits applied")
            && !wire.contains("\"name\":\"context_freehand\"")
            && wire.contains("compact")
            && !wire.contains("one_response")
            && !wire.contains("two_response")
    );
    assert!(commit(&mut session).is_err());
    assert_eq!(
        session
            .tree
            .entries
            .iter()
            .filter(|e| e.batch.is_some())
            .count(),
        1
    );
    fs::remove_dir_all(dir).unwrap();
}

/// 【会话存储】【并发升级】无参数，验证竞争同一父节点的两个升级请求只能提交一个批次，无返回值。
#[test]
fn concurrent_upgrades_do_not_write_to_a_replaced_file() {
    let dir = temp_dir("freehand-race");
    let store = Store::new(dir.clone());
    let tree = history();
    let first = pending(&tree, json!({"ops":[{"op":"drop","ids":["1"]}]}));
    let mut second = first.clone();
    second.id = super::session::generate_entry_id();
    let path = store.create(&tree).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let write = |entry| {
        barrier.wait();
        store.append_batch(&path, &tree, entry).is_ok()
    };
    let outcomes = std::thread::scope(|scope| {
        let left = scope.spawn(|| write(&first));
        let right = write(&second);
        [left.join().unwrap(), right]
    });
    assert_ne!(outcomes[0], outcomes[1]);
    let recovered = Store::load_file(&path).unwrap();
    let winner = if outcomes[0] { first } else { second };
    assert_eq!(recovered.leaf_id.as_ref(), Some(&winner.id));
    assert_eq!(recovered.entries.len(), tree.entries.len() + 1);
    fs::remove_dir_all(dir).unwrap();
}

/// 【会话存储】【原文变化】无参数，验证落盘前原始内容有变化时，即使节点 ID 未变也不得覆盖磁盘记录，无返回值。
#[test]
fn same_ids_are_insufficient_when_the_stored_target_changed() {
    let dir = temp_dir("freehand-target");
    let store = Store::new(dir.clone());
    let tree = history();
    let batch = pending(&tree, json!({"ops":[{"op":"drop","ids":["1"]}]}));
    let mut changed = tree.clone();
    changed.entries[0].kind = Kind::Message {
        message: user_msg("禁止覆盖新内容"),
    };
    let path = store.create(&changed).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(store.append_batch(&path, &tree, &batch).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_dir_all(dir).unwrap();
}

/// 【上下文自管理】【失败回执】无参数，验证正常拒绝可随旧会话恢复，磁盘已有新消息时拒绝回写旧分支，无返回值。
#[tokio::test]
async fn rejection_feedback_does_not_rewind_a_concurrent_branch() {
    use super::session::freehand::turn_end::report_failure;
    let dir = temp_dir("freehand-failure");
    let store = Store::new(dir.clone());
    let mut runtime = test_runtime(&dir);
    runtime.store = Some(store.clone());
    for concurrent in [false, true] {
        let mut before = history();
        let (collector, out) = run(&mut before, json!({"ops":[{"op":"drop","ids":["1"]}]}));
        let receipts = [result(&mut before, &collector, out)];
        let mut disk = before.clone();
        if concurrent {
            add(&mut disk, user_msg("new message"));
        }
        let path = store.create(&disk).unwrap();
        let bytes = fs::read(&path).unwrap();
        let model = make_model(
            "test",
            "test",
            WireApi::AnthropicMessages,
            "https://example.invalid",
        );
        let mut session = BuiltinSession::with_mode(
            before,
            Some(path.clone()),
            "/tmp".into(),
            model,
            ThinkingLevel::Off,
            ExecutionMode::Yolo,
        );
        report_failure(&runtime, &mut session, &receipts, "stale_snapshot");
        // 1. 【上下文自管理】【本地反馈】拒绝记录只能附着一次，不能显示为成功，也不能提交原编辑
        let wire = serde_json::to_string(&session.tree.model_messages()).unwrap();
        assert!(wire.contains("one_response") && wire.matches("turn rejected").count() == 1);
        assert!(session.tree.entries.iter().all(|e| e.batch.is_none()));
        // 2. 【上下文自管理】【磁盘复核】有并发分支时只保留内存反馈，不覆盖新叶节点
        let restored = Store::load_file(&path).unwrap();
        assert_eq!(restored.header.version, disk.header.version);
        if concurrent {
            assert_eq!(restored.leaf_id, disk.leaf_id);
            assert!(fs::read(&path).unwrap() == bytes);
        } else {
            assert_eq!(restored.model_messages(), session.tree.model_messages());
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
