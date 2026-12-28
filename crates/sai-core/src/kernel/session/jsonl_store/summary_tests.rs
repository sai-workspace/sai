//! 【会话存储】【摘要回归】验证流式摘要、缓存刷新与会话恢复的一致性。

use super::*;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntryKind, SessionTitleSource};

/// 【会话存储】【构造样本】按 version 创建带用户消息和多次重命名的会话，返回内存会话树。
fn sample(version: u32) -> SessionTree {
    let mut tree = SessionTree::new("/work".into(), Some("parent".into()));
    tree.header.version = version;
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "first prompt".into(),
            }],
            timestamp: 1,
        },
    });
    for (title, source) in [
        ("default", None),
        ("auto", Some(SessionTitleSource::Auto)),
        ("manual", Some(SessionTitleSource::Manual)),
        (" last manual ", Some(SessionTitleSource::Manual)),
        ("new auto", Some(SessionTitleSource::Auto)),
        (" ", Some(SessionTitleSource::Manual)),
    ] {
        tree.append(SessionEntryKind::SessionInfo {
            title: title.into(),
            source,
        });
    }
    tree
}

/// 【会话存储】【验证增量】跨仓库副本复用未变文件，追加、删除和同名重建都应刷新。
#[test]
fn index_reuses_unchanged_files_and_tracks_changes() {
    let dir = std::env::temp_dir().join(format!("sai-index-{:x}", rand::random::<u64>()));
    let store = JsonlSessionStore::new(dir.clone());
    let copy = store.clone();
    let tree = sample(3);
    let path = store.create(&tree).unwrap();
    let mut draft = SessionTree::new("/work".into(), None);
    let draft_path = store.create(&draft).unwrap();
    let first = store.list(None);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].title, "last manual");
    assert_eq!(first[0].parent_session_id.as_deref(), Some("parent"));
    assert_eq!(copy.list(Some("/work")).len(), 1);
    assert_eq!(copy.index.lock().unwrap().scans, 2);
    let entry = draft.append(SessionEntryKind::SessionInfo {
        title: "now active".into(),
        source: None,
    });
    copy.append(&draft_path, &entry).unwrap();
    assert_eq!(store.list(None).len(), 2);
    assert_eq!(store.index.lock().unwrap().scans, 3);
    std::fs::remove_file(&draft_path).unwrap();
    JsonlSessionStore::create_at_path(&path, &draft).unwrap();
    let list = copy.list(None);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "now active");
    assert_eq!(store.index.lock().unwrap().scans, 4);
    std::fs::remove_dir_all(dir).unwrap();
}

/// 【会话存储】【链接版本】列表排序与版本校验都需以实际会话文件为准，链接不变时仍需识别目标更新。
#[cfg(unix)]
#[test]
fn summary_reuses_linked_history_until_target_changes() {
    let dir = std::env::temp_dir().join(format!("sai-link-{:x}", rand::random::<u64>()));
    let store = JsonlSessionStore::new(dir.clone());
    let mut tree = sample(3);
    let path = store.create(&tree).unwrap();
    let target = dir.join("target");
    std::fs::rename(&path, &target).unwrap();
    std::fs::File::open(&target)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert_eq!(store.list(None)[0].title, "last manual");
    assert_eq!(store.list(None)[0].title, "last manual");
    assert_eq!(store.index.lock().unwrap().scans, 1);
    let rename = tree.append(SessionEntryKind::SessionInfo {
        title: "updated".into(),
        source: Some(SessionTitleSource::Manual),
    });
    store.append(&target, &rename).unwrap();
    assert_eq!(store.list(None)[0].title, "updated");
    assert_eq!(store.index.lock().unwrap().scans, 2);
    std::fs::remove_dir_all(dir).unwrap();
}
/// 【会话存储】【验证恢复边界】比较各版本、空白行、损坏记录及不完整末尾的摘要与完整解码结果。
#[test]
fn streamed_summary_honors_journal_boundaries() {
    for version in [3, 4] {
        let tree = sample(version);
        let mut data = format!("\n{}\n", serde_json::to_string(&tree.header).unwrap());
        assert!(
            summary::read(data.as_bytes(), String::new())
                .unwrap()
                .is_none()
        );
        for entry in &tree.entries {
            data.push_str(&serde_json::to_string(entry).unwrap());
            let item = summary::read(data.as_bytes(), String::new())
                .unwrap()
                .unwrap();
            let (tree, end) = journal::decode(data.as_bytes()).unwrap();
            assert_eq!(end, data.len());
            assert_eq!(item.title, tree.derived_title());
            data.push('\n');
        }
        let valid = data.len();
        data.push_str("{broken");
        assert_eq!(journal::decode(data.as_bytes()).unwrap().1, valid);
        assert!(
            summary::read(data.as_bytes(), String::new())
                .unwrap()
                .is_some()
        );
        data.push('\n');
        assert_eq!(
            summary::read(data.as_bytes(), String::new()).is_err(),
            version == 4
        );
    }
}
