//! 【内置内核】【JSONL 会话持久化】按工作目录编码分桶存放树状 JSONL v3 会话文件，
//! 支持追加落盘、按 ID 恢复与按最近修改时间排序列出历史会话。

pub(crate) mod journal;
mod lookup;

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::acp::SessionSummary;

use super::{SessionEntry, SessionHeader, SessionTree};

/// 基于本地文件系统的追加写 JSONL v3 会话仓库。
#[derive(Debug, Clone)]
pub struct JsonlSessionStore {
    root: PathBuf,
}

impl JsonlSessionStore {
    /// 创建指向指定根目录的 JSONL 会话仓库。
    ///
    /// 参数:
    /// - `root`: 会话文件存放根目录
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// 【内置内核】【新建会话文件】创建目录并写入 JSONL 首行 `SessionHeader` 及初始节点。
    ///
    /// 参数:
    /// - `tree`: 待持久化的会话树
    ///
    /// 返回:
    /// - 落盘成功的 JSONL 文件路径
    pub fn create(&self, tree: &SessionTree) -> Result<PathBuf> {
        let dir = self.root.join(encode_cwd_bucket(&tree.header.cwd));
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("无法创建会话目录 {}", dir.display()))?;
        let ts_slug = tree.header.timestamp.replace([':', '.'], "-");
        let file_name = format!("{ts_slug}_{}.jsonl", sanitize_filename(&tree.header.id));
        let path = dir.join(file_name);

        Self::create_at_path(&path, tree)?;
        Ok(path)
    }

    /// 在指定绝对路径初始化一份新的 JSONL 会话文件（供常驻 Bot 固定路径 `bots/<id>/session.jsonl` 使用）。
    ///
    /// 参数:
    /// - `path`: 目标 JSONL 文件绝对路径
    /// - `tree`: 待写入的会话树
    pub fn create_at_path(path: &Path, tree: &SessionTree) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("无法创建会话父目录 {}", parent.display()))?;
        }
        let _writer = journal::lock_writer(path)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .with_context(|| format!("无法创建会话文件 {}", path.display()))?;
        let header_line = serde_json::to_string(&tree.header)?;
        writeln!(file, "{header_line}")?;
        for entry in &tree.entries {
            let line = serde_json::to_string(entry)?;
            writeln!(file, "{line}")?;
        }
        file.flush()?;
        Ok(())
    }

    /// 直接从指定 JSONL 文件路径加载完整的树状会话。
    ///
    /// 参数:
    /// - `path`: JSONL 文件路径
    ///
    /// 返回:
    /// - 反序列化完成的 `SessionTree`
    pub fn load_file(path: &Path) -> Result<SessionTree> {
        read_jsonl_tree(path)
    }

    /// 【内置内核】【追加写入单条节点】以 `O_APPEND` 方式向既有会话文件追加一行 JSON。
    ///
    /// 参数:
    /// - `path`: 目标会话 JSONL 路径
    /// - `entry`: 待追加的树节点
    pub fn append(&self, path: &Path, entry: &SessionEntry) -> Result<()> {
        journal::append(path, entry, None, None)
    }

    /// 按会话 ID 快速探测本机目录中是否存在对应内置 JSONL 会话文件（不读取与反序列化文件内容）。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID 或前缀
    ///
    /// 返回:
    /// - 存在匹配命名的 `.jsonl` 文件时返回 `true`
    pub fn has_session_fast(&self, session_id: &str) -> bool {
        let target = sanitize_filename(session_id.trim());
        if target.is_empty() {
            return false;
        }
        let exact_suffix = format!("_{target}.jsonl");
        let prefix_marker = format!("_{target}");
        let Ok(buckets) = std::fs::read_dir(&self.root) else {
            return false;
        };
        for bucket in buckets.filter_map(Result::ok) {
            let dir = bucket.path();
            if !dir.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file_entry in files.filter_map(Result::ok) {
                let name = file_entry.file_name();
                let Some(s) = name.to_str() else {
                    continue;
                };
                if !s.ends_with(".jsonl") {
                    continue;
                }
                if s.ends_with(&exact_suffix) || s.contains(&prefix_marker) {
                    return true;
                }
            }
        }
        false
    }

    /// 列出已落盘的全部或指定目录的历史会话摘要（按最近更新时间倒序）。
    ///
    /// 参数:
    /// - `cwd_filter`: 可选工作目录过滤条件
    ///
    /// 返回:
    /// - 会话摘要列表
    pub fn list(&self, cwd_filter: Option<&str>) -> Vec<SessionSummary> {
        self.history_files(cwd_filter)
            .into_iter()
            .filter_map(|(modified, path)| {
                let tree = read_jsonl_tree(&path).ok()?;
                if cwd_filter.is_some_and(|cwd| !cwd.trim().is_empty() && cwd != tree.header.cwd)
                    || !tree.has_substantive_content()
                {
                    return None;
                }
                Some(SessionSummary {
                    title: tree.derived_title(),
                    session_id: tree.header.id,
                    cwd: tree.header.cwd,
                    updated_at: modified.to_rfc3339(),
                    backend: "builtin".to_owned(),
                    parent_session_id: tree.header.parent_session,
                })
            })
            .collect()
    }

    /// 【会话管理】【继续主会话】返回 cwd 下最近的有效主会话，忽略子会话、草稿和不可读记录。
    pub fn latest_main(&self, cwd: &str) -> Option<SessionTree> {
        // 1. 【会话管理】【筛选文件头】不同路径可能编码到同一目录，先核对原始目录和父会话
        self.history_files(Some(cwd))
            .into_iter()
            .find_map(|(_, path)| {
                let header = session_header(&path)?;
                if header.cwd != cwd || header.parent_session.is_some() {
                    return None;
                }
                // 2. 【会话管理】【按需读取】确认首个可恢复的会话后停止读取更早的历史
                let (_, tree) = load_candidate(path, &header.id).ok()?;
                tree.has_substantive_content().then_some(tree)
            })
    }

    /// 【会话管理】【排序历史】按 cwd_filter 限定目录，返回按修改时间倒序排列的时间与路径。
    fn history_files(
        &self,
        cwd_filter: Option<&str>,
    ) -> Vec<(chrono::DateTime<chrono::Utc>, PathBuf)> {
        if !self.root.is_dir() {
            return Vec::new();
        }
        let dirs: Vec<PathBuf> = match cwd_filter.map(str::trim).filter(|s| !s.is_empty()) {
            Some(cwd) => vec![self.root.join(encode_cwd_bucket(cwd))],
            None => std::fs::read_dir(&self.root)
                .ok()
                .map(|rd| {
                    rd.filter_map(Result::ok)
                        .map(|e| e.path())
                        .filter(|p| p.is_dir())
                        .collect()
                })
                .unwrap_or_default(),
        };

        let mut files = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                    continue;
                }
                let modified = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                files.push((chrono::DateTime::<chrono::Utc>::from(modified), path));
            }
        }
        files.sort_unstable_by(|a, b| b.cmp(a));
        files
    }

    /// 【内置内核】【删除会话】按完整会话 ID 查找并删除对应 JSONL 会话文件及其写锁边车文件。
    ///
    /// 参数:
    /// - `session_id`: 目标会话完整 ID（仅接受精确匹配，避免误删前缀相近的会话）
    ///
    /// 返回:
    /// - 成功时返回被删除会话文件的绝对路径
    pub fn delete(&self, session_id: &str) -> Result<PathBuf> {
        let target = session_id.trim();
        if target.is_empty() {
            return Err(anyhow!("会话 ID 不能为空"));
        }
        // 1. 遍历全部工作目录桶，仅列目录与读取候选文件首行头部
        let Ok(buckets) = std::fs::read_dir(&self.root) else {
            return Err(anyhow!("未找到内置会话: {target}"));
        };
        for bucket in buckets.filter_map(Result::ok) {
            let dir = bucket.path();
            if !dir.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file_entry in files.filter_map(Result::ok) {
                let path = file_entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                    continue;
                }
                if session_header(&path).is_none_or(|header| header.id != target) {
                    continue;
                }
                // 2. 命中精确 ID 后删除会话文件，并尽力清理同名写锁文件
                std::fs::remove_file(&path)
                    .with_context(|| format!("删除会话文件失败 {}", path.display()))?;
                let mut lock_path = path.as_os_str().to_owned();
                lock_path.push(".lock");
                let _ = std::fs::remove_file(PathBuf::from(lock_path));
                return Ok(path);
            }
        }
        Err(anyhow!("未找到内置会话: {target}"))
    }
}

/// 【会话管理】【复核文件】读取 path 对应的会话树，确认其完整 ID 仍为 id 后返回路径和会话树。
fn load_candidate(path: PathBuf, id: &str) -> Result<(PathBuf, SessionTree)> {
    let tree = read_jsonl_tree(&path)?;
    anyhow::ensure!(tree.header.id == id, "会话文件已变化，请重新选择会话");
    Ok((path, tree))
}

/// 【内置内核】【读取会话头】从 path 的首个非空行解析会话头，返回内容或带路径的读取错误。
fn read_session_header(path: &Path) -> Result<SessionHeader> {
    let reader = BufReader::new(
        std::fs::File::open(path)
            .with_context(|| format!("无法打开会话文件 {}", path.display()))?,
    );
    for line in reader.split(b'\n') {
        let line = line.with_context(|| format!("无法读取 {} 的会话头", path.display()))?;
        if !line.iter().all(u8::is_ascii_whitespace) {
            let header: SessionHeader = serde_json::from_slice(&line)
                .with_context(|| format!("解析 {} 的会话头失败", path.display()))?;
            anyhow::ensure!(
                header.record_type == "session",
                "{} 的会话头类型无效",
                path.display()
            );
            return Ok(header);
        }
    }
    Err(anyhow!("{} 缺少会话头", path.display()))
}

/// 【内置内核】【浏览历史】返回 path 的有效会话头，忽略不能读取的文件。
fn session_header(path: &Path) -> Option<SessionHeader> {
    read_session_header(path).ok()
}

/// 从磁盘完整解析单个 JSONL v3 会话文件。
pub fn read_jsonl_tree(path: &Path) -> Result<SessionTree> {
    let bytes =
        std::fs::read(path).with_context(|| format!("读取会话文件失败 {}", path.display()))?;
    journal::decode(&bytes).map(|(tree, _)| tree)
}

/// 将工作目录路径稳定编码为跨平台安全目录名（参考 pi `--path--` 风格）。
pub fn encode_cwd_bucket(cwd: &str) -> String {
    let trimmed = cwd.trim().trim_start_matches(['/', '\\']);
    let mut out = String::with_capacity(trimmed.len() + 4);
    out.push_str("--");
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    out.push_str("--");
    out
}

fn sanitize_filename(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::session::{SessionEntryKind, SessionTitleSource};

    /// 【会话管理】【继续主会话】按同一秒内的修改时间排序，跳过空白、子会话和目录编码冲突。
    #[test]
    fn latest_main_skips_drafts_workers_and_other_workspaces() {
        let dir = std::env::temp_dir().join(format!("sai-latest-{:x}", rand::random::<u64>()));
        let store = JsonlSessionStore::new(dir.clone());
        let cwd = "/one/two";
        let other = "/one-two";
        assert_eq!(encode_cwd_bucket(cwd), encode_cwd_bucket(other));
        for (id, workspace, parent, millis) in [
            ("old", cwd, None, 100),
            ("latest", cwd, None, 200),
            ("worker", cwd, Some("latest"), 300),
            ("other", other, None, 400),
            ("draft", cwd, None, 500),
        ] {
            let mut tree = SessionTree::new(workspace.into(), parent.map(str::to_owned));
            tree.header.id = id.into();
            if id != "draft" {
                tree.append(SessionEntryKind::SessionInfo {
                    title: id.into(),
                    source: None,
                });
            }
            let path = store.create(&tree).unwrap();
            let time = std::time::UNIX_EPOCH
                + std::time::Duration::from_millis(1_700_000_000_000 + millis);
            OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        assert_eq!(store.latest_main(cwd).unwrap().header.id, "latest");
        assert_eq!(store.latest_main(other).unwrap().header.id, "other");
        let ids: Vec<_> = store
            .list(Some(cwd))
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(ids, ["worker", "latest", "old"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 【会话管理】【探测缺失】验证缺失返回空，损坏候选保留错误，健康的完整 ID 仍优先。
    #[test]
    fn lookup_distinguishes_missing_and_corrupt_history() {
        let dir = std::env::temp_dir().join(format!("sai-probe-{:x}", rand::random::<u64>()));
        let store = JsonlSessionStore::new(dir.clone());
        assert!(
            store
                .load_if_found("missing", Some("/project"))
                .unwrap()
                .is_none()
        );

        let mut tree = SessionTree::new("/project".into(), None);
        tree.header.id = "fixture-broken".into();
        let damaged = store.create(&tree).unwrap();
        std::fs::write(&damaged, b"\xff invalid session header\n").unwrap();
        assert!(store.load_if_found("missing", None).unwrap().is_none());
        for id in ["fixture-broken", "fixture-b"] {
            let error = store.load_if_found(id, None).unwrap_err().to_string();
            assert!(error.contains("会话头"));
            assert!(error.contains(damaged.to_string_lossy().as_ref()));
        }

        tree.header.id = "fixture".into();
        let path = store.create(&tree).unwrap();
        let renamed = path.with_file_name("renamed.jsonl");
        std::fs::rename(path, &renamed).unwrap();
        assert_eq!(
            store.load_if_found("fixture", None).unwrap().unwrap().0,
            renamed
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 【会话管理】【保留读取错误】历史根路径存在却不能遍历时，不返回未命中。
    #[test]
    fn lookup_does_not_hide_an_unreadable_history_root() {
        let path = std::env::temp_dir().join(format!("sai-probe-root-{:x}", rand::random::<u64>()));
        std::fs::write(&path, b"not a directory").unwrap();
        let store = JsonlSessionStore::new(path.clone());
        let error = store.load_if_found("missing", None).unwrap_err();
        assert!(error.to_string().contains("无法读取会话目录"));
        std::fs::remove_file(&path).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(path.with_extension("missing"), &path).unwrap();
            let error = store.load_if_found("missing", None).unwrap_err();
            assert!(error.to_string().contains("无法读取会话目录"));
            std::fs::remove_file(path).unwrap();
        }
    }
    /// 【会话管理】【匹配前缀】验证同目录和不同目录的冲突都要求使用更长的 ID。
    #[test]
    fn ambiguous_prefix_does_not_select_an_arbitrary_session() {
        let dir = std::env::temp_dir().join(format!("sai-prefix-{:x}", rand::random::<u64>()));
        let store = JsonlSessionStore::new(dir.clone());
        for (cwd, id) in [("/a", "abc-1"), ("/a", "abc-2"), ("/b", "abc-3")] {
            let mut tree = SessionTree::new(cwd.into(), None);
            tree.header.id = id.into();
            store.create(&tree).unwrap();
        }
        let error = store.load("abc", Some("/b")).unwrap_err().to_string();
        assert!(error.contains("匹配多个"));
        let mut exact = SessionTree::new("/c".into(), None);
        exact.header.id = "abc".into();
        store.create(&exact).unwrap();
        assert_eq!(store.load("abc", Some("/b")).unwrap().1.header.id, "abc");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 【内置内核】【恢复历史】验证文件改名后仍按头部标识查找，完整匹配优先于前缀。
    #[test]
    fn load_prefers_exact_header_id_over_prefix_and_filename() {
        let dir = std::env::temp_dir().join(format!("sai-load-{:x}", rand::random::<u64>()));
        let store = JsonlSessionStore::new(dir.clone());
        let mut tree = SessionTree::new("/first".into(), None);
        tree.header.id = "target-other".into();
        store.create(&tree).unwrap();
        tree.header.id = "target".into();
        tree.header.cwd = "/second".into();
        let original = store.create(&tree).unwrap();
        let renamed = original.with_file_name("renamed.jsonl");
        std::fs::rename(original, &renamed).unwrap();
        assert_eq!(store.load("target", Some("/first")).unwrap().0, renamed);
        assert_eq!(
            store.load("target-o", None).unwrap().1.header.id,
            "target-other"
        );
        assert!(store.load("missing", None).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 【内置内核】【删除会话】验证仅删除精确匹配 ID 的会话文件并清理锁文件。
    #[test]
    fn delete_removes_only_exact_session_and_lock_sidecar() {
        let dir = std::env::temp_dir().join(format!("sai-delete-{:x}", rand::random::<u64>()));
        let store = JsonlSessionStore::new(dir.clone());
        let mut tree = SessionTree::new("/first".into(), None);
        tree.header.id = "keep-target".into();
        let keep_path = store.create(&tree).unwrap();
        tree.header.id = "target".into();
        tree.header.cwd = "/second".into();
        let delete_path = store.create(&tree).unwrap();
        let mut lock_path = delete_path.clone().into_os_string();
        lock_path.push(".lock");
        let lock_path = PathBuf::from(lock_path);
        std::fs::write(&lock_path, b"").unwrap();

        // 1. 前缀相近的会话不受影响
        assert!(store.delete("keep").is_err());
        assert!(keep_path.exists());
        assert!(delete_path.exists());

        // 2. 精确 ID 删除文件并清理锁文件
        assert_eq!(store.delete("target").unwrap(), delete_path);
        assert!(!delete_path.exists());
        assert!(!lock_path.exists());
        assert!(keep_path.exists());
        assert!(store.load("target", None).is_err());
        assert!(store.delete("target").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn list_surfaces_parent_session_id_from_jsonl_header() {
        let dir = std::env::temp_dir().join(format!(
            "sai-jsonl-parent-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let store = JsonlSessionStore::new(dir.clone());

        // 1. 创建带有 parent_session 的子会话与无父级的普通会话
        let mut child_tree =
            SessionTree::new("/workspace/other-repo".into(), Some("bot_alpha".into()));
        let child_id = child_tree.header.id.clone();
        let path = store.create(&child_tree).expect("create child session");
        let entry = child_tree.append(SessionEntryKind::SessionInfo {
            title: "跨目录子代理任务".into(),
            source: Some(SessionTitleSource::Manual),
        });
        store.append(&path, &entry).expect("append title");

        let mut normal_tree = SessionTree::new("/workspace/other-repo".into(), None);
        let normal_id = normal_tree.header.id.clone();
        let normal_path = store.create(&normal_tree).expect("create normal session");
        let normal_entry = normal_tree.append(SessionEntryKind::SessionInfo {
            title: "无关跨目录普通会话".into(),
            source: Some(SessionTitleSource::Manual),
        });
        store
            .append(&normal_path, &normal_entry)
            .expect("append title");

        // 2. 列出摘要并校验 parent_session_id 完整透传
        let list = store.list(None);
        let child = list
            .iter()
            .find(|s| s.session_id == child_id)
            .expect("child summary should exist");
        assert_eq!(child.parent_session_id.as_deref(), Some("bot_alpha"));
        assert_eq!(child.cwd, "/workspace/other-repo");

        let normal = list
            .iter()
            .find(|s| s.session_id == normal_id)
            .expect("normal summary should exist");
        assert!(normal.parent_session_id.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 【内置内核】【回合统计持久化】验证统计节点可写入 JSONL 并在会话上下文恢复时跳过模型消息。
    #[test]
    fn turn_metrics_round_trip_without_context_pollution() {
        let dir = std::env::temp_dir().join(format!(
            "sai-jsonl-metrics-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let store = JsonlSessionStore::new(dir.clone());
        let mut tree = SessionTree::new("/workspace/metrics".into(), None);
        tree.append(SessionEntryKind::Message {
            message: crate::kernel::ai::LlmMessage::User {
                content: vec![crate::kernel::ai::ContentBlock::Text {
                    text: "统计测试".into(),
                }],
                timestamp: 1,
            },
        });
        let metrics = crate::acp::TurnMetrics {
            finished_at_ms: 1_700_000_000_000,
            elapsed_ms: 2_400,
            ttft_ms: Some(320),
            tokens_per_second: Some(42.5),
            output_tokens: 102,
            context_tokens: 8_192,
            cache_hit_percent: Some(75),
            model_label: "test-model".into(),
            stop_reason: "end_turn".into(),
        };
        tree.append(SessionEntryKind::TurnMetrics {
            metrics: metrics.clone(),
        });
        let path = store.create(&tree).expect("create metrics session");
        let restored = JsonlSessionStore::load_file(&path).expect("load metrics session");
        let restored_metrics = restored
            .entries
            .iter()
            .find_map(|entry| match &entry.kind {
                SessionEntryKind::TurnMetrics { metrics } => Some(metrics),
                _ => None,
            })
            .expect("metrics entry should survive round trip");
        assert_eq!(restored_metrics, &metrics);
        assert_eq!(restored.build_context().messages.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
