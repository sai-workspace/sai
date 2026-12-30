//! 【Winc Agent】【多后端会话发现】统一只读扫描本机全部内核与外部 ACP 历史会话，
//! 支持内置内核（`builtin`）、Antigravity CLI（`agy`）、OpenAI Codex（`codex`）与 Claude Code（`claude`），
//! 并与当前活跃后端实时上报的 `SessionsListed` 列表去重合并，避免列表仅呈现单一后端会话。

mod scanners;

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};

use anyhow::{Result, anyhow};

use crate::acp::SessionSummary;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::paths;

/// 每个后端默认最多扫描的最近历史会话条数，保证列表刷新在毫秒级完成。
pub const DEFAULT_MAX_SESSIONS_PER_BACKEND: usize = 60;

/// 标题摘要最大字符数。
const MAX_TITLE_CHARS: usize = 68;

/// 多后端会话目录根路径集合（供生产默认路径与测试隔离临时目录复用）。
#[derive(Debug, Clone, Default)]
pub struct DiscoveryRoots {
    /// 内置内核 JSONL 会话根目录（如 `~/.config/sai-agent/sessions`）
    pub builtin_sessions: Option<PathBuf>,
    /// Antigravity CLI 根目录（如 `~/.gemini/antigravity-cli`）
    pub agy_root: Option<PathBuf>,
    /// OpenAI Codex 会话根目录（如 `~/.codex/sessions`）
    pub codex_sessions: Option<PathBuf>,
    /// Claude Code 项目会话根目录（如 `~/.claude/projects`）
    pub claude_projects: Option<PathBuf>,
}

impl DiscoveryRoots {
    /// 构建指向本机默认配置目录的多后端探测路径集合。
    pub fn system_default() -> Self {
        let home = paths::home_dir();
        Self {
            builtin_sessions: Some(paths::kernel_sessions_dir()),
            agy_root: home
                .as_ref()
                .map(|h| h.join(".gemini").join("antigravity-cli")),
            codex_sessions: home.as_ref().map(|h| h.join(".codex").join("sessions")),
            claude_projects: home.as_ref().map(|h| h.join(".claude").join("projects")),
        }
    }
}

/// 将任意后端别名规范化为统一短标识（`builtin` / `agy` / `codex` / `claude` / 其他小写名称）。
///
/// 参数:
/// - `raw`: 原始后端规格串或名称
///
/// 返回:
/// - 规范化后的短标识
pub fn canonical_backend_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "builtin".to_owned();
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "daemon" | "sai-daemon"
    ) {
        return "daemon".to_owned();
    }
    crate::acp::resolve_acp_spec(Some(trimmed), "builtin").label
}

/// 返回后端标识对应的紧凑展示徽标文案。
///
/// 参数:
/// - `backend`: 后端规范标识
///
/// 返回:
/// - 适用于侧栏与选择器的短名称（如 `内置` / `Daemon` / `AGY` / `Codex` / `Claude`）
pub fn backend_display_badge(backend: &str) -> String {
    match canonical_backend_id(backend).as_str() {
        "builtin" => "内置".to_owned(),
        "daemon" => "Daemon".to_owned(),
        "agy" => "AGY".to_owned(),
        "codex" => "Codex".to_owned(),
        "claude" => "Claude".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "opencode" => "OpenCode".to_owned(),
        other => other.to_owned(),
    }
}

/// 扫描本机全部已安装后端的最近历史会话，并按更新时间倒序返回。
///
/// 参数:
/// - `max_per_backend`: 每个后端最多收集的会话条数
///
/// 返回:
/// - 汇总后的多后端历史会话摘要列表
pub fn discover_all_backend_sessions(max_per_backend: usize) -> Vec<SessionSummary> {
    discover_sessions_from_roots(&DiscoveryRoots::system_default(), max_per_backend)
}

/// 按显式根目录集合扫描全部后端的最近历史会话（便于测试注入临时目录）。
///
/// 参数:
/// - `roots`: 各后端本地落盘目录配置
/// - `max_per_backend`: 每个后端最多收集的会话条数
///
/// 返回:
/// - 汇总并按更新时间倒序排列的多后端历史会话列表
pub fn discover_sessions_from_roots(
    roots: &DiscoveryRoots,
    max_per_backend: usize,
) -> Vec<SessionSummary> {
    let limit = max_per_backend.max(1);
    let mut all = Vec::new();
    // 1. 扫描内置内核 JSONL 会话
    if let Some(dir) = &roots.builtin_sessions {
        all.extend(scanners::scan_builtin_sessions(dir, limit));
    }
    // 2. 扫描 Antigravity CLI 历史索引与 brain 日志
    if let Some(dir) = &roots.agy_root {
        all.extend(scanners::scan_agy_sessions(dir, limit));
    }
    // 3. 扫描 OpenAI Codex rollout JSONL 会话
    if let Some(dir) = &roots.codex_sessions {
        all.extend(scanners::scan_codex_sessions(dir, limit));
    }
    // 4. 扫描 Claude Code 项目 JSONL 会话
    if let Some(dir) = &roots.claude_projects {
        all.extend(scanners::scan_claude_sessions(dir, limit));
    }
    sort_sessions_newest_first(&mut all);
    all
}

/// 【会话管理】【删除会话】按后端标识与完整会话 ID 删除本地磁盘上的对应会话记录。
///
/// 参数:
/// - `backend`: 会话所属后端标识（`builtin` / `agy` / `codex` / `claude`）
/// - `session_id`: 目标会话完整 ID
/// - `roots`: 各后端本地落盘目录集合
///
/// 返回:
/// - 成功时返回被删除会话文件或目录的路径
pub fn delete_session(backend: &str, session_id: &str, roots: &DiscoveryRoots) -> Result<PathBuf> {
    let id = session_id.trim();
    if id.is_empty() {
        return Err(anyhow!("会话 ID 不能为空"));
    }
    let backend = canonical_backend_id(backend);
    match backend.as_str() {
        "builtin" => {
            let root = roots
                .builtin_sessions
                .clone()
                .unwrap_or_else(paths::kernel_sessions_dir);
            JsonlSessionStore::new(root).delete(id)
        }
        "codex" => {
            let root = roots
                .codex_sessions
                .as_deref()
                .ok_or_else(|| anyhow!("Codex 会话目录未配置"))?;
            scanners::delete_codex_session(root, id)
        }
        "claude" => {
            let root = roots
                .claude_projects
                .as_deref()
                .ok_or_else(|| anyhow!("Claude 会话目录未配置"))?;
            scanners::delete_claude_session(root, id)
        }
        "agy" => {
            let root = roots
                .agy_root
                .as_deref()
                .ok_or_else(|| anyhow!("AGY 数据目录未配置"))?;
            scanners::delete_agy_session(root, id)
        }
        other => Err(anyhow!("暂不支持删除 {other} 后端会话")),
    }
}

/// 【会话管理】【删除会话】使用本机默认多后端目录删除指定后端与 ID 的会话，返回被删除路径。
pub fn delete_session_with_default_roots(backend: &str, session_id: &str) -> Result<PathBuf> {
    delete_session(backend, session_id, &DiscoveryRoots::system_default())
}

/// 将活跃后端实时上报的会话列表与多后端本地扫描结果去重合并。
///
/// 合并规则：
/// - 为实时列表中缺少 `backend` 的条目补全当前活跃后端标识；
/// - 同一 `(backend, session_id)` 优先保留实时条目并补齐本地扫描的缺失标题或工作目录；
/// - 最终统一按最近更新时间倒序排列。
///
/// 参数:
/// - `live`: 当前活跃后端通过 ACP `SessionsListed` 上报的列表
/// - `active_backend`: 当前活跃后端规范标识
/// - `discovered`: 本机多后端磁盘扫描结果
///
/// 返回:
/// - 去重合并并按时间倒序排列的最终会话清单
pub fn merge_backend_sessions(
    live: &[SessionSummary],
    active_backend: &str,
    discovered: Vec<SessionSummary>,
) -> Vec<SessionSummary> {
    let active_id = canonical_backend_id(active_backend);
    let mut index_by_key: HashMap<(String, String), usize> = HashMap::new();
    let mut merged: Vec<SessionSummary> = Vec::with_capacity(live.len() + discovered.len());

    // 1. 先载入当前活跃后端实时上报的条目，保证新会话与实时状态优先
    for item in live {
        if item.session_id.trim().is_empty() {
            continue;
        }
        let backend = if item.backend.trim().is_empty() {
            active_id.clone()
        } else {
            canonical_backend_id(&item.backend)
        };
        let key = (backend.clone(), item.session_id.clone());
        if index_by_key.contains_key(&key) {
            continue;
        }
        let mut entry = item.clone();
        entry.backend = backend;
        index_by_key.insert(key, merged.len());
        merged.push(entry);
    }

    // 2. 合入多后端本地磁盘发现的条目，并对同键条目补齐缺失字段
    for mut item in discovered {
        if item.session_id.trim().is_empty() {
            continue;
        }
        item.backend = canonical_backend_id(&item.backend);
        let key = (item.backend.clone(), item.session_id.clone());
        if let Some(&pos) = index_by_key.get(&key) {
            let existing = &mut merged[pos];
            if existing.title.trim().is_empty() && !item.title.trim().is_empty() {
                existing.title = item.title;
            }
            if existing.cwd.trim().is_empty() && !item.cwd.trim().is_empty() {
                existing.cwd = item.cwd;
            }
            if existing.updated_at.trim().is_empty() && !item.updated_at.trim().is_empty() {
                existing.updated_at = item.updated_at;
            }
            if existing.parent_session_id.is_none() && item.parent_session_id.is_some() {
                existing.parent_session_id = item.parent_session_id;
            }
        } else {
            index_by_key.insert(key, merged.len());
            merged.push(item);
        }
    }

    // 3. 跨后端统一按最近更新时间倒序排序
    sort_sessions_newest_first(&mut merged);
    merged
}

/// 过滤系统指令模板文本并提炼干净的单行用户提问标题。
pub(super) fn pick_meaningful_user_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for prefix in [
        "# AGENTS.md",
        "<environment_context>",
        "<INSTRUCTIONS>",
        "<permissions",
        "<collaboration_mode>",
        "<turn_aborted>",
        "<system-reminder>",
        "<local-command-",
        "<command-name>",
    ] {
        if trimmed.starts_with(prefix) {
            return None;
        }
    }
    let cleaned = clean_title(trimmed);
    (!cleaned.is_empty()).then_some(cleaned)
}

/// 清理换行、空白与多余图片占位标签，生成紧凑单行标题。
pub(super) fn clean_title(raw: &str) -> String {
    let mut lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() > 1 && lines[0].starts_with("[图片") && lines[0].ends_with(']') {
        lines.remove(0);
    }
    let joined = lines
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() <= MAX_TITLE_CHARS {
        joined
    } else {
        let mut s: String = joined.chars().take(MAX_TITLE_CHARS - 1).collect();
        s.push('…');
        s
    }
}

/// 将 Unix 秒时间戳格式化为 RFC3339 字符串。
pub(super) fn format_unix_secs(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    Utc.timestamp_opt(secs, 0)
        .single()
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default()
}

/// 按更新时间倒序排列会话列表（无法解析时间戳的条目排在末尾）。
fn sort_sessions_newest_first(list: &mut [SessionSummary]) {
    list.sort_by(|a, b| {
        let ta = parse_sort_timestamp(&a.updated_at);
        let tb = parse_sort_timestamp(&b.updated_at);
        tb.cmp(&ta)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
}

/// 解析会话更新时间为可用于跨后端比较的 Unix 毫秒时间戳。
fn parse_sort_timestamp(raw: &str) -> i64 {
    let t = raw.trim();
    if t.is_empty() {
        return i64::MIN;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return dt.timestamp_millis();
    }
    if let Ok(n) = t.parse::<i64>() {
        return if n > 10_000_000_000 { n } else { n * 1000 };
    }
    i64::MIN
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn discovers_and_merges_sessions_across_builtin_agy_codex_and_claude() {
        let base =
            std::env::temp_dir().join(format!("winc-multi-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // 1. 构造 builtin JSONL 会话
        let builtin_dir = base.join("builtin/--tmp-demo--");
        std::fs::create_dir_all(&builtin_dir).unwrap();
        std::fs::write(
            builtin_dir.join("2026-12-06_sai-1.jsonl"),
            concat!(
                r#"{"type":"session","version":3,"id":"sai-1","timestamp":"2026-12-06T05:00:00Z","cwd":"/tmp/demo"}"#,
                "\n",
                r#"{"id":"m1","parentId":null,"timestamp":"2026-12-06T05:00:01Z","type":"session_info","title":"内置内核重构"}"#,
                "\n"
            ),
        )
        .unwrap();

        // 2. 构造 agy history.jsonl 与 brain transcript
        let agy_dir = base.join("agy");
        std::fs::create_dir_all(agy_dir.join("brain/agy-2/.system_generated/logs")).unwrap();
        std::fs::write(
            agy_dir.join("history.jsonl"),
            r#"{"display":"/model","timestamp":1796533110000,"workspace":"/tmp/demo","conversationId":"agy-1","type":"slash_command"}
{"display":"排查 AGY 流式渲染问题","timestamp":1796533120000,"workspace":"/tmp/demo","conversationId":"agy-1"}
"#,
        )
        .unwrap();
        std::fs::write(
            agy_dir.join("brain/agy-2/.system_generated/logs/transcript.jsonl"),
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-06T06:00:00Z","content":"<USER_REQUEST>\n分析探索卡片排版\n</USER_REQUEST>\nActive Workspaces:\n- /tmp/demo\n"}"#,
        )
        .unwrap();

        // 3. 构造 codex rollout JSONL（包含应忽略的 AGENTS.md 系统块与真实用户提问）
        let codex_dir = base.join("codex/2026/12/06");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("rollout-2026-12-06-cdx1.jsonl"),
            concat!(
                r#"{"timestamp":"2026-12-06T05:42:07Z","type":"session_meta","payload":{"session_id":"cdx-1","cwd":"/tmp/demo"}}"#,
                "\n",
                r##"{"timestamp":"2026-12-06T05:42:08Z","type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions"}]}}"##,
                "\n",
                r#"{"timestamp":"2026-12-06T05:42:09Z","type":"event_msg","payload":{"type":"user_message","message":"优化 Codex 多标签切换"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 4. 构造 claude 项目 JSONL（以及应忽略的 agent-* 子代理文件）
        let claude_dir = base.join("claude/-tmp-demo");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("cld-1.jsonl"),
            r#"{"type":"user","isSidechain":false,"sessionId":"cld-1","cwd":"/tmp/demo","message":{"role":"user","content":"审查 Claude 工具卡片"}}
"#,
        )
        .unwrap();
        std::fs::write(
            claude_dir.join("agent-sub1.jsonl"),
            r#"{"type":"user","isSidechain":true,"sessionId":"sub-1","cwd":"/tmp/demo","message":{"role":"user","content":"subagent"}}
"#,
        )
        .unwrap();

        let roots = DiscoveryRoots {
            builtin_sessions: Some(base.join("builtin")),
            agy_root: Some(agy_dir),
            codex_sessions: Some(base.join("codex")),
            claude_projects: Some(base.join("claude")),
        };
        let discovered = discover_sessions_from_roots(&roots, 20);
        let backends: HashSet<&str> = discovered.iter().map(|s| s.backend.as_str()).collect();
        assert!(
            backends.contains("builtin"),
            "missing builtin: {discovered:?}"
        );
        assert!(backends.contains("agy"), "missing agy: {discovered:?}");
        assert!(backends.contains("codex"), "missing codex: {discovered:?}");
        assert!(
            backends.contains("claude"),
            "missing claude: {discovered:?}"
        );
        assert!(
            discovered.iter().all(|s| s.session_id != "sub-1"),
            "claude subagent sidechain must be ignored"
        );
        let cdx = discovered.iter().find(|s| s.session_id == "cdx-1").unwrap();
        assert_eq!(cdx.title, "优化 Codex 多标签切换");
        assert_eq!(cdx.cwd, "/tmp/demo");
        let agy2 = discovered.iter().find(|s| s.session_id == "agy-2").unwrap();
        assert_eq!(agy2.title, "分析探索卡片排版");
        assert_eq!(agy2.cwd, "/tmp/demo");

        // 5. 验证实时列表与磁盘扫描去重合并（实时条目不重复且保留跨后端历史）
        let live = vec![SessionSummary {
            session_id: "sai-1".into(),
            cwd: "/tmp/demo".into(),
            title: String::new(),
            updated_at: "2026-12-06T09:00:00Z".into(),
            backend: String::new(),
            parent_session_id: None,
        }];
        let merged = merge_backend_sessions(&live, "builtin", discovered);
        let sai_matches: Vec<_> = merged.iter().filter(|s| s.session_id == "sai-1").collect();
        assert_eq!(sai_matches.len(), 1);
        assert_eq!(sai_matches[0].backend, "builtin");
        assert_eq!(sai_matches[0].title, "内置内核重构");
        assert!(merged.len() >= 5);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn deletes_builtin_codex_claude_and_agy_sessions_by_exact_id() {
        let base = std::env::temp_dir().join(format!(
            "sai-delete-discovery-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let builtin_dir = base.join("builtin/--tmp-demo--");
        std::fs::create_dir_all(&builtin_dir).unwrap();
        let builtin_file = builtin_dir.join("2026-12-06_sai-1.jsonl");
        std::fs::write(
            &builtin_file,
            concat!(
                r#"{"type":"session","version":3,"id":"sai-1","timestamp":"2026-12-06T05:00:00Z","cwd":"/tmp/demo"}"#,
                "\n",
                r#"{"id":"m1","parentId":null,"timestamp":"2026-12-06T05:00:01Z","type":"session_info","title":"内置内核重构"}"#,
                "\n"
            ),
        )
        .unwrap();
        let agy_dir = base.join("agy");
        std::fs::create_dir_all(agy_dir.join("brain/agy-2/.system_generated/logs")).unwrap();
        let agy_history = agy_dir.join("history.jsonl");
        std::fs::write(
            &agy_history,
            concat!(
                r#"{"display":"排查 AGY","conversationId":"agy-2"}"#,
                "\n",
                r#"{"display":"保留","conversationId":"agy-1"}"#,
                "\n"
            ),
        )
        .unwrap();
        let codex_dir = base.join("codex/2026/12/06");
        std::fs::create_dir_all(&codex_dir).unwrap();
        let codex_file = codex_dir.join("rollout-cdx1.jsonl");
        std::fs::write(
            &codex_file,
            r#"{"type":"session_meta","payload":{"session_id":"cdx-1","cwd":"/tmp/demo"}}"#,
        )
        .unwrap();
        let claude_dir = base.join("claude/-tmp-demo");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join("cld-1.jsonl");
        std::fs::write(
            &claude_file,
            r#"{"type":"user","isSidechain":false,"sessionId":"cld-1","cwd":"/tmp/demo"}"#,
        )
        .unwrap();

        let roots = DiscoveryRoots {
            builtin_sessions: Some(base.join("builtin")),
            agy_root: Some(agy_dir.clone()),
            codex_sessions: Some(base.join("codex")),
            claude_projects: Some(base.join("claude")),
        };

        // 1. 各后端按精确 ID 删除对应存储
        assert_eq!(
            delete_session("builtin", "sai-1", &roots).unwrap(),
            builtin_file
        );
        assert!(!builtin_file.exists());
        assert_eq!(
            delete_session("codex", "cdx-1", &roots).unwrap(),
            codex_file
        );
        assert!(!codex_file.exists());
        assert_eq!(
            delete_session("claude", "cld-1", &roots).unwrap(),
            claude_file
        );
        assert!(!claude_file.exists());
        delete_session("agy", "agy-2", &roots).unwrap();
        assert!(!agy_dir.join("brain/agy-2").exists());
        let history = std::fs::read_to_string(&agy_history).unwrap();
        assert!(!history.contains("agy-2") && history.contains("agy-1"));

        // 2. 重复删除或不存在的 ID 返回错误，不支持的后端给出明确提示
        assert!(delete_session("builtin", "sai-1", &roots).is_err());
        assert!(delete_session("codex", "missing", &roots).is_err());
        assert!(delete_session("gemini", "any", &roots).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
