//! 【内置内核】【冷缓存与应急 0-LLM 微压缩、工作集防震荡与双水位图片卸载规划】
//! 严格恪守前缀缓存优先原则：
//! 1. 热缓存活跃期绝不原地折叠历史工具输出（避免击穿 100k+ 热 KV 前缀）；
//! 2. 仅在真实闲置过期（上游缓存已失效）或溢出急救（`Emergency`）时执行 0-LLM 去重与 6 级高熵结构索引卡片折叠；
//! 3. 双水位图片卸载采用 `16 MiB -> <= 8 MiB` 字节低水位滞回，彻底杜绝大图逐轮击穿前缀。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::kernel::ai::{ContentBlock, LlmMessage};

pub use super::snip::{
    archived_range_metadata, build_emergency_snip_compaction, collect_verbatim_user_anchors,
    extract_deterministic_tool_evidence,
};
use super::snip::join_text_blocks;
use super::tool_preview::{
    build_structural_tool_card, looks_like_tool_failure, plan_image_offload,
};
use super::{SessionEntry, SessionEntryKind, SessionTree};

/// 热尾部默认原样保留的最近工具结果条数（模型大概率正在引用它们）。
pub const KEEP_RECENT_TOOL_RESULTS: usize = 4;
/// 压力期卡片折叠单条字符门槛（仅显式调用时生效）。
pub const PRESSURE_FOLD_MIN_CHARS: usize = 4_000;
/// 闲置期（缓存已过期）轻压缩折叠单条字符门槛。
pub const IDLE_FOLD_MIN_CHARS: usize = 2_000;
/// 紧急期折叠单条字符门槛。
pub const EMERGENCY_FOLD_MIN_CHARS: usize = 1_024;
/// 压力期单次批量冻结微压缩的最小绝对回收量。
pub const PRESSURE_MIN_NET_SAVED_TOKENS: u64 = 20_000;
/// 压力期单次批量冻结微压缩的最小比例回收量。
pub const PRESSURE_MIN_SAVED_RATIO: f64 = 0.15;
/// 默认闲置微压缩门槛（分钟）：真实最后一次 LLM 响应后超过该时长（上游缓存已过期）才执行 0-LLM 轻压缩。
pub const DEFAULT_IDLE_MICROCOMPACT_MINUTES: u64 = 30;
/// `CacheRetention::Long`（1h+ 长缓存）下的闲置微压缩门槛（分钟），防止在 1 小时热窗内误触发。
pub const LONG_CACHE_IDLE_MICROCOMPACT_MINUTES: u64 = 65;

/// Stage-1 微压缩运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicroCompactMode {
    /// 压力期（保留枚举以兼容显式调用与单测；主循环热缓存期间不再自动触发）
    #[allow(dead_code)]
    Pressure,
    /// 闲置恢复期（上游 KV Cache 已真实过期）：执行 0-LLM 去重与结构卡片折叠（>2000 字）
    Idle,
    /// 紧急兜底期（上下文溢出恢复前夕）：最大化 0-LLM 回收
    Emergency,
}

impl MicroCompactMode {
    pub const fn as_reason(self) -> &'static str {
        match self {
            Self::Pressure => "pressure",
            Self::Idle => "idle",
            Self::Emergency => "emergency",
        }
    }

    const fn fold_min_chars(self) -> usize {
        match self {
            Self::Pressure => PRESSURE_FOLD_MIN_CHARS,
            Self::Idle => IDLE_FOLD_MIN_CHARS,
            Self::Emergency => EMERGENCY_FOLD_MIN_CHARS,
        }
    }
}

/// 单次 Stage-1 微压缩规划结果（纯只读规划，未修改会话树）。
#[derive(Debug, Clone)]
pub struct MicroCompactPlan {
    /// 需要新增折叠的工具结果：`tool_call_id -> 折叠后的短指针或结构索引卡片`
    pub folded_tool_results: HashMap<String, String>,
    /// 本次新增卸载图片的节点 ID 列表
    pub offloaded_image_entries: Vec<String>,
    /// 预计本次净回收的 Token 数
    pub estimated_tokens_saved: u64,
    /// 本次通过同目标去重回收的条数
    pub deduped_count: usize,
    /// 本次通过结构索引卡片折叠回收的条数
    pub card_folded_count: usize,
    /// 因重读 >= 2 次被自动保护的工作集文件路径（用于观测与单测）
    pub working_set_pinned: Vec<String>,
    /// 触发原因标签
    pub reason: &'static str,
}

impl MicroCompactPlan {
    pub fn is_empty(&self) -> bool {
        self.folded_tool_results.is_empty() && self.offloaded_image_entries.is_empty()
    }
}

/// 工具调用元信息（供去重与结构索引卡片使用）。
#[derive(Debug, Clone)]
struct CallMeta {
    dedupe_key: Option<String>,
    target_hint: Option<String>,
    read_norm_path: Option<String>,
    read_is_full: bool,
}

/// 规划一次 0-LLM 微压缩（去重 + 6 级高熵结构卡片 + 工作集防震荡 + 双水位图片卸载）。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `cwd`: 当前工作目录（用于路径归一化）
/// - `context_window`: 模型有效上下文窗口
/// - `mode`: 运行模式（闲置 / 紧急 / 显式压力）
/// - `at_auto_trigger`: 是否已达 L2 自动压缩触发线
///
/// 返回:
/// - 满足门禁时返回 `Some(MicroCompactPlan)`，否则返回 `None`
pub fn plan_microcompact(
    tree: &SessionTree,
    cwd: &str,
    context_window: u64,
    mode: MicroCompactMode,
    at_auto_trigger: bool,
) -> Option<MicroCompactPlan> {
    let path = tree.path_to_leaf();
    let active_start = active_span_start_after_compaction(&path);
    let active_slice = &path[active_start..];
    if active_slice.is_empty() {
        return None;
    }

    // 1. 收集当前活跃区段内已生效的既有折叠与图片卸载集合，避免重复计算
    let mut already_folded: HashSet<String> = HashSet::new();
    let mut already_offloaded_images: HashSet<String> = HashSet::new();
    for entry in active_slice {
        if let SessionEntryKind::MicroCompact {
            folded_tool_results,
            offloaded_image_entries,
            ..
        } = &entry.kind
        {
            for cid in folded_tool_results.keys() {
                already_folded.insert(cid.clone());
            }
            for eid in offloaded_image_entries {
                already_offloaded_images.insert(eid.clone());
            }
        }
    }

    // 2. 索引所有 Assistant 发出的 ToolCall 元数据 + 统计文件 `read` 频次以识别工作集
    let mut call_meta: HashMap<String, CallMeta> = HashMap::new();
    let mut read_path_counts: HashMap<String, usize> = HashMap::new();
    for entry in active_slice {
        if let SessionEntryKind::Message {
            message: LlmMessage::Assistant(asst),
        } = &entry.kind
        {
            for (cid, name, args) in asst.tool_calls() {
                let meta = build_call_meta(&name, &args, cwd);
                if let Some(ref p) = meta.read_norm_path {
                    *read_path_counts.entry(p.clone()).or_insert(0) += 1;
                }
                call_meta.insert(cid, meta);
            }
        }
    }

    // 同一活跃跨度被重读 >= 2 次的文件自动升级为 Working-Set Pin
    let working_set_paths: BTreeSet<String> = read_path_counts
        .into_iter()
        .filter(|(_, cnt)| *cnt >= 2)
        .map(|(p, _)| p)
        .collect();

    // 3. 收集所有纯文本工具结果节点（保留时间顺序）
    struct ToolResultRow<'a> {
        entry_id: &'a str,
        call_id: &'a str,
        tool_name: &'a str,
        text: String,
        has_images: bool,
        failed: bool,
    }
    let mut rows: Vec<ToolResultRow<'_>> = Vec::new();
    for entry in active_slice {
        let SessionEntryKind::Message {
            message:
                LlmMessage::ToolResult {
                    tool_call_id,
                    tool_name,
                    content,
                    is_error,
                    ..
                },
        } = &entry.kind
        else {
            continue;
        };
        let has_images = content
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. }));
        let text = join_text_blocks(content);
        let failed = looks_like_tool_failure(&text, *is_error);
        rows.push(ToolResultRow {
            entry_id: &entry.id,
            call_id: tool_call_id.as_str(),
            tool_name: tool_name.as_str(),
            text,
            has_images,
            failed,
        });
    }

    let mut new_folds: HashMap<String, String> = HashMap::new();
    let mut saved_tokens = 0u64;
    let mut deduped_count = 0usize;
    let mut card_folded_count = 0usize;

    // 4. Pass 1A：同目标零损去重（从新到旧扫描，最新保留完整，较早替换为短指针）
    let mut seen_dedupe: HashMap<String, String> = HashMap::new();
    let mut seen_full_read: HashMap<String, String> = HashMap::new();

    for row in rows.iter().rev() {
        if row.failed || row.has_images {
            continue;
        }
        let Some(meta) = call_meta.get(row.call_id) else {
            continue;
        };

        let superseded_by: Option<String> = if let Some(ref key) = meta.dedupe_key {
            if let Some(latest_eid) = seen_dedupe.get(key) {
                Some(latest_eid.clone())
            } else if let Some(ref rp) = meta.read_norm_path
                && let Some(latest_full_eid) = seen_full_read.get(rp)
            {
                Some(latest_full_eid.clone())
            } else {
                seen_dedupe.insert(key.clone(), row.entry_id.to_string());
                if meta.read_is_full
                    && let Some(ref rp) = meta.read_norm_path
                {
                    seen_full_read.insert(rp.clone(), row.entry_id.to_string());
                }
                None
            }
        } else {
            None
        };

        if let Some(latest_eid) = superseded_by
            && !already_folded.contains(row.call_id)
            && row.text.len() >= 256
        {
            let target_label = meta.target_hint.as_deref().unwrap_or(row.tool_name);
            let replacement = format!(
                "[superseded] earlier `{}` on `{}` replaced by newer call (entry `{latest_eid}`); \
                 original preserved at entry `{}` (`history_read(entry_id=\"{}\")`).",
                row.tool_name, target_label, row.entry_id, row.entry_id
            );
            let before_tok = (row.text.len() as u64 / 4).max(1);
            let after_tok = (replacement.len() as u64 / 4).max(1);
            if before_tok > after_tok + 16 {
                saved_tokens = saved_tokens.saturating_add(before_tok - after_tok);
                new_folds.insert(row.call_id.to_string(), replacement);
                deduped_count += 1;
            }
        }
    }

    // 5. Pass 1B：热尾之外大体积工具结果折叠为 6 级高熵结构索引卡片（尊重工作集防震荡 Pin）
    let keep_hot = match mode {
        MicroCompactMode::Emergency => 2,
        MicroCompactMode::Pressure | MicroCompactMode::Idle => KEEP_RECENT_TOOL_RESULTS,
    };
    let fold_cutoff = rows.len().saturating_sub(keep_hot);
    let min_chars = mode.fold_min_chars();

    for row in &rows[..fold_cutoff] {
        if row.failed
            || row.has_images
            || already_folded.contains(row.call_id)
            || new_folds.contains_key(row.call_id)
            || row.text.chars().count() < min_chars
        {
            continue;
        }
        let meta = call_meta.get(row.call_id);
        if mode != MicroCompactMode::Emergency
            && let Some(m) = meta
            && let Some(ref rp) = m.read_norm_path
            && working_set_paths.contains(rp)
        {
            continue;
        }
        let target_hint = meta.and_then(|m| m.target_hint.as_deref());
        let card = build_structural_tool_card(row.tool_name, target_hint, row.entry_id, &row.text);
        let before_tok = (row.text.len() as u64 / 4).max(1);
        let after_tok = (card.len() as u64 / 4).max(1);
        if before_tok > after_tok + 64 {
            saved_tokens = saved_tokens.saturating_add(before_tok - after_tok);
            new_folds.insert(row.call_id.to_string(), card);
            card_folded_count += 1;
        }
    }

    // 6. 同步检查双水位图片卸载（带 <= 8 MiB 低水位滞回）
    let mut offloaded_images = Vec::new();
    if let Some((img_ids, img_saved)) = plan_image_offload(active_slice, &already_offloaded_images)
    {
        offloaded_images = img_ids;
        saved_tokens = saved_tokens.saturating_add(img_saved);
    }

    if new_folds.is_empty() && offloaded_images.is_empty() {
        return None;
    }

    // 7. 净回收门禁校验
    let passes_gate = match mode {
        MicroCompactMode::Pressure => {
            let ratio_floor = (context_window as f64 * PRESSURE_MIN_SAVED_RATIO) as u64;
            let required = ratio_floor.max(PRESSURE_MIN_NET_SAVED_TOKENS);
            if at_auto_trigger {
                saved_tokens >= required.min(16_384)
            } else {
                saved_tokens >= required
            }
        }
        MicroCompactMode::Idle => saved_tokens >= 4_000 || !offloaded_images.is_empty(),
        MicroCompactMode::Emergency => saved_tokens >= 512 || !offloaded_images.is_empty(),
    };

    if !passes_gate {
        return None;
    }

    Some(MicroCompactPlan {
        folded_tool_results: new_folds,
        offloaded_image_entries: offloaded_images,
        estimated_tokens_saved: saved_tokens,
        deduped_count,
        card_folded_count,
        working_set_pinned: working_set_paths.into_iter().collect(),
        reason: mode.as_reason(),
    })
}

/// 仅检查是否触发双水位图片卸载（不折叠任何文本工具结果，仅在超过 16 MiB 或 24 张硬上限时触发一次滞回批卸载）。
pub fn plan_image_only_offload(tree: &SessionTree) -> Option<MicroCompactPlan> {
    let path = tree.path_to_leaf();
    let active_start = active_span_start_after_compaction(&path);
    let active_slice = &path[active_start..];
    let mut already_offloaded: HashSet<String> = HashSet::new();
    for entry in active_slice {
        if let SessionEntryKind::MicroCompact {
            offloaded_image_entries,
            ..
        } = &entry.kind
        {
            for id in offloaded_image_entries {
                already_offloaded.insert(id.clone());
            }
        }
    }
    let (img_ids, img_saved) = plan_image_offload(active_slice, &already_offloaded)?;
    Some(MicroCompactPlan {
        folded_tool_results: HashMap::new(),
        offloaded_image_entries: img_ids,
        estimated_tokens_saved: img_saved,
        deduped_count: 0,
        card_folded_count: 0,
        working_set_pinned: Vec::new(),
        reason: "image_watermark",
    })
}

/// 规划一次性卸载活跃上下文中全部未卸载的图片节点（用于 HTTP 400 图片尺寸/参数报错后的会话自愈）。
///
/// 参数:
/// - `tree`: 当前会话树
///
/// 返回:
/// - 若存在可卸载的图片节点则返回对应的 `MicroCompactPlan`，否则返回 `None`
pub fn plan_all_images_offload(tree: &SessionTree) -> Option<MicroCompactPlan> {
    let path = tree.path_to_leaf();
    let active_start = active_span_start_after_compaction(&path);
    let active_slice = &path[active_start..];
    let mut already_offloaded: HashSet<String> = HashSet::new();
    for entry in active_slice {
        if let SessionEntryKind::MicroCompact {
            offloaded_image_entries,
            ..
        } = &entry.kind
        {
            for id in offloaded_image_entries {
                already_offloaded.insert(id.clone());
            }
        }
    }
    let mut to_offload: Vec<String> = Vec::new();
    let mut image_count = 0u64;
    for entry in active_slice {
        if already_offloaded.contains(&entry.id) {
            continue;
        }
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        let blocks = match message {
            LlmMessage::User { content, .. } | LlmMessage::ToolResult { content, .. } => {
                content.as_slice()
            }
            LlmMessage::Assistant(_) => &[],
        };
        let cnt = blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count();
        if cnt > 0 {
            to_offload.push(entry.id.clone());
            image_count += cnt as u64;
        }
    }
    if to_offload.is_empty() {
        return None;
    }
    Some(MicroCompactPlan {
        folded_tool_results: HashMap::new(),
        offloaded_image_entries: to_offload,
        estimated_tokens_saved: image_count.saturating_mul(1_150),
        deduped_count: 0,
        card_folded_count: 0,
        working_set_pinned: Vec::new(),
        reason: "image_error_recovery",
    })
}

/// 计算活跃区段起点（从最后一条 `Compaction` 检查点的 `first_kept_entry_id` 算起；无则从其后首节点算起）。
pub fn active_span_start_after_compaction(path: &[&SessionEntry]) -> usize {
    let Some(comp_idx) = path
        .iter()
        .rposition(|e| matches!(e.kind, SessionEntryKind::Compaction { .. }))
    else {
        return 0;
    };
    if let SessionEntryKind::Compaction {
        first_kept_entry_id: Some(kept_id),
        ..
    } = &path[comp_idx].kind
        && let Some(pos) = path[..comp_idx].iter().position(|e| e.id == *kept_id)
    {
        return pos;
    }
    comp_idx + 1
}

fn build_call_meta(name: &str, args: &Value, cwd: &str) -> CallMeta {
    match name {
        "read" => {
            let raw_path = args["path"].as_str().unwrap_or("").trim();
            let norm = normalize_tool_path(cwd, raw_path);
            let offset = args["offset"].as_u64();
            let limit = args["limit"].as_u64();
            let read_is_full = offset.is_none() && limit.is_none();
            let dedupe_key = (!norm.is_empty()).then(|| {
                format!(
                    "read|{}|{}|{}",
                    norm,
                    offset.map_or_else(|| "*".into(), |v| v.to_string()),
                    limit.map_or_else(|| "*".into(), |v| v.to_string())
                )
            });
            CallMeta {
                dedupe_key,
                target_hint: (!raw_path.is_empty()).then(|| raw_path.to_string()),
                read_norm_path: (!norm.is_empty()).then_some(norm),
                read_is_full,
            }
        }
        "ls" | "find" | "grep" => {
            let raw_path = args["path"].as_str().unwrap_or(".").trim();
            let norm = normalize_tool_path(cwd, raw_path);
            let mut canonical = BTreeMap::new();
            if let Some(obj) = args.as_object() {
                for (k, v) in obj {
                    if k == "path" {
                        canonical.insert(k.clone(), Value::String(norm.clone()));
                    } else {
                        canonical.insert(k.clone(), v.clone());
                    }
                }
            }
            let key_json = serde_json::to_string(&canonical).unwrap_or_default();
            let hint = match name {
                "grep" => {
                    let pat = args["pattern"].as_str().unwrap_or("");
                    Some(format!("{pat} @ {raw_path}"))
                }
                "find" => {
                    let pat = args["pattern"].as_str().unwrap_or("*");
                    Some(format!("{pat} @ {raw_path}"))
                }
                _ => Some(raw_path.to_string()),
            };
            CallMeta {
                dedupe_key: Some(format!("{name}|{key_json}")),
                target_hint: hint,
                read_norm_path: None,
                read_is_full: false,
            }
        }
        "bash" => {
            let cmd = args["command"].as_str().unwrap_or("").trim();
            let normalized_cmd = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
            let dedupe_key = is_safe_readonly_shell_cmd(&normalized_cmd)
                .then(|| format!("bash|{}|{}", normalize_tool_path(cwd, "."), normalized_cmd));
            CallMeta {
                dedupe_key,
                target_hint: (!normalized_cmd.is_empty())
                    .then(|| normalized_cmd.chars().take(80).collect()),
                read_norm_path: None,
                read_is_full: false,
            }
        }
        "edit" | "write" => {
            let raw_path = args["path"].as_str().unwrap_or("").trim();
            CallMeta {
                dedupe_key: None,
                target_hint: (!raw_path.is_empty()).then(|| raw_path.to_string()),
                read_norm_path: None,
                read_is_full: false,
            }
        }
        _ => CallMeta {
            dedupe_key: None,
            target_hint: None,
            read_norm_path: None,
            read_is_full: false,
        },
    }
}

/// 严格白名单判断一条 `bash` 命令是否为幂等只读查询（排除管道、重定向、链式拼接与写操作）。
fn is_safe_readonly_shell_cmd(cmd: &str) -> bool {
    if cmd.is_empty()
        || cmd.contains('|')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains(';')
        || cmd.contains("&&")
        || cmd.contains("$(")
        || cmd.contains('`')
    {
        return false;
    }
    let lower = cmd.to_ascii_lowercase();
    let prefixes = [
        "git status",
        "git diff",
        "git log",
        "git branch",
        "git show ",
        "ls",
        "dir",
        "pwd",
        "get-childitem",
        "get-location",
    ];
    prefixes.iter().any(|p| {
        lower == p.trim()
            || lower.starts_with(&format!("{} ", p.trim()))
            || lower.starts_with(p)
    })
}

/// 基于 `cwd` 对路径做词法归一化（Windows 大小写不敏感、统一 `/` 分隔符），避免 `./a.rs` 与 `D:\repo\a.rs` 无法去重。
pub fn normalize_tool_path(cwd: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let p = Path::new(trimmed);
    let joined: PathBuf = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(pre) => parts.push(pre.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        }
    }
    let normalized = parts.join("/");
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// 【Winc Agent】【图片报错自愈】判断模型返回的错误是否可能由超限或不被接受的历史图片负载导致。
///
/// 参数:
/// - `message`: 上游模型返回的错误文案
///
/// 返回:
/// - 命中 HTTP 400 参数拒绝或视觉尺寸限制特征时返回 `true`
pub fn is_image_request_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let is_http_400 = lower.contains("http 400") || lower.contains("invalid_request_error");
    let mentions_image = lower.contains("image")
        || lower.contains("dimension")
        || lower.contains("pixel")
        || lower.contains("base64")
        || lower.contains("11133")
        || lower.contains("invalid request parameters");
    is_http_400 && mentions_image
}

#[cfg(test)]
mod image_recovery_tests {
    use super::*;

    #[test]
    fn recognizes_workbuddy_and_vision_400_errors() {
        assert!(is_image_request_error(
            "HTTP 400: WorkBuddy: Invalid request parameters: the request parameters were rejected by the model provider (model provider's code invalid_request_error) (HTTP 400, 11133, request id f20dd2df)"
        ));
        assert!(is_image_request_error(
            "HTTP 400: invalid_request_error: At least one of the image dimensions exceed max allowed size: 3000 pixels"
        ));
        assert!(!is_image_request_error("HTTP 502: Bad Gateway"));
        assert!(!is_image_request_error("HTTP 429: rate_limit_exceeded"));
    }

    #[test]
    fn plan_all_images_offload_clears_active_images_and_is_idempotent() {
        let mut tree = SessionTree::new("/tmp/demo".into(), None);
        let img_entry = tree.append(SessionEntryKind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                content: vec![
                    ContentBlock::Text {
                        text: "Read mobile.png".into(),
                    },
                    ContentBlock::Image {
                        mime_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                ],
                is_error: false,
                timestamp: 1,
            },
        });
        let plan = plan_all_images_offload(&tree).expect("should plan offload");
        assert_eq!(plan.offloaded_image_entries, vec![img_entry.id.clone()]);

        tree.append(SessionEntryKind::MicroCompact {
            folded_tool_results: Default::default(),
            offloaded_image_entries: plan.offloaded_image_entries,
            tokens_saved: plan.estimated_tokens_saved,
            reason: "image_error_recovery".into(),
        });
        assert!(plan_all_images_offload(&tree).is_none());
        let built = tree.build_context();
        assert!(built.messages.iter().all(|m| match m {
            LlmMessage::ToolResult { content, .. } => {
                !content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Image { .. }))
            }
            _ => true,
        }));
    }
}
