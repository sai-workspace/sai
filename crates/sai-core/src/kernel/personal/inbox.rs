//! 【Personal Agent】【全局 `Needs You` 异步收件箱】统一汇聚全机所有 Bot、例行任务、
//! 权限审批、出站域名放行、`ask_user` 提问与只读巡检建议，支持桌面/TUI/手机/微信一键裁决。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::policy::{GrantScope, IrreversibleAction};

/// `Needs You` 待办条目类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NeedsYouKind {
    /// 高风险工具或不可逆操作审批
    Approval {
        tool_name: String,
        target_summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        irreversible: Option<IrreversibleAction>,
    },
    /// 后台任务遇到未授权出站域名
    EgressApproval { domain: String, url: String },
    /// Bot 提出的决策问题（含一键快捷回复建议）
    Question {
        #[serde(default)]
        options: Vec<InboxOption>,
    },
    /// 只读巡检（`Look around`）产出的可执行建议（需人工同意后才派发 Worker）
    Suggestion {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggested_prompt: Option<String>,
    },
    /// 长程 `Goal` 触发熔断或预算受阻
    GoalBlocked { session_id: String, reason: String },
}

/// 供桌面/移动端一键点选的快捷回复选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub primary: bool,
}

/// 收件箱条目生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouStatus {
    Pending,
    Resolved,
    Dismissed,
    Expired,
}

/// 用户的裁决动作类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum InboxResolutionKind {
    /// 仅批准本次执行
    ApproveOnce,
    /// 按指定作用域批准（会话 / 例行任务 / 限时）
    ApproveScoped { scope: GrantScope },
    /// 拒绝本次执行（附可选原因回传给模型）
    Deny {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// 回复决策选项或自由文本
    Answer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_id: Option<String>,
        text: String,
    },
    /// 采纳 `Look around` 只读建议并启动执行
    AcceptSuggestion,
    /// 忽略/关闭条目
    Dismiss,
}

/// 记录在条目上的最终决议详情。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxResolution {
    pub kind: InboxResolutionKind,
    pub resolved_by: String,
    pub resolved_at: DateTime<Utc>,
}

/// 单条全局 `Needs You` 待办事项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouItem {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_id: Option<String>,
    pub title: String,
    pub detail: String,
    pub payload: NeedsYouKind,
    pub status: NeedsYouStatus,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<InboxResolution>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct InboxFile {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(super) actions: std::collections::BTreeMap<String, super::approvals::PendingAction>,
    #[serde(default)]
    pub(super) items: Vec<NeedsYouItem>,
}

/// 全局 `Needs You` 收件箱持久化仓储（原子写盘）。
#[derive(Debug, Clone)]
pub struct InboxStore {
    path: PathBuf,
}

impl InboxStore {
    /// 以指定文件路径构造 [`InboxStore`]。
    ///
    /// 参数:
    /// - `path`: 收件箱 JSON 文件路径
    ///
    /// 返回:
    /// - `InboxStore` 实例
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// 以默认用户配置路径构造 [`InboxStore`]。
    pub fn default_store() -> Self {
        Self::new(crate::paths::kernel_inbox_path())
    }

    /// 返回底层存储路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 向收件箱投递一条新的 `Needs You` 待办条目并原子落盘。
    ///
    /// 参数:
    /// - `item`: 待投递条目（若 `id` 为空会自动生成唯一短标识）
    ///
    /// 返回:
    /// - 落盘后的完整 [`NeedsYouItem`]
    pub fn enqueue(&self, mut item: NeedsYouItem) -> Result<NeedsYouItem> {
        if item.id.trim().is_empty() {
            item.id = generate_inbox_id();
        }
        let _lock = self.write_lock()?;
        let mut data = self.load_file()?;
        anyhow::ensure!(
            !data.items.iter().any(|i| i.id == item.id),
            "收件箱条目已存在"
        );
        data.items.push(item.clone());
        self.save_file(&data)?;
        Ok(item)
    }

    /// 列出全部待处理的 `Needs You` 条目（自动将已过期项标为 `Expired`，按创建时间倒序排列）。
    ///
    /// 参数:
    /// - `bot_filter`: 可选按指定 `bot_id` 过滤
    /// - `now`: 当前 UTC 时刻
    ///
    /// 返回:
    /// - 未裁决的 [`NeedsYouItem`] 列表
    pub fn list_pending(
        &self,
        bot_filter: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Vec<NeedsYouItem>> {
        let _lock = self.write_lock()?;
        let mut data = self.load_file()?;
        let mut dirty = false;
        for item in &mut data.items {
            if item.status == NeedsYouStatus::Pending
                && item.expires_at.is_some_and(|exp| now >= exp)
            {
                item.status = NeedsYouStatus::Expired;
                dirty = true;
            }
        }
        if dirty {
            self.save_file(&data)?;
        }
        let mut pending: Vec<NeedsYouItem> = data
            .items
            .into_iter()
            .filter(|i| i.status == NeedsYouStatus::Pending)
            .filter(|i| bot_filter.is_none_or(|b| i.bot_id == b))
            .collect();
        pending.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(pending)
    }

    /// 使用当前 UTC 时刻列出全部待处理的 `Needs You` 条目（供不直接依赖 `chrono` 的前端宿主调用）。
    pub fn list_pending_now(&self, bot_filter: Option<&str>) -> Result<Vec<NeedsYouItem>> {
        self.list_pending(bot_filter, Utc::now())
    }

    /// 按 `id` 裁决一条待处理条目并写回磁盘。
    ///
    /// 参数:
    /// - `item_id`: 目标条目 ID
    /// - `kind`: 裁决动作
    /// - `resolved_by`: 裁决来源标识（如 `"tui"` / `"winc"` / `"wechat"` / `"mobile"`）
    ///
    /// 返回:
    /// - 裁决后的完整条目；若条目不存在或已非 `Pending` 返回错误
    pub fn resolve(
        &self,
        item_id: &str,
        kind: InboxResolutionKind,
        resolved_by: &str,
    ) -> Result<NeedsYouItem> {
        let _lock = self.write_lock()?;
        let mut data = self.load_file()?;
        let Some(item) = data.items.iter_mut().find(|i| i.id == item_id) else {
            anyhow::bail!("未找到收件箱条目：{item_id}");
        };
        anyhow::ensure!(
            item.status == NeedsYouStatus::Pending,
            "收件箱条目 {item_id} 当前状态为 {:?}，无法重复裁决",
            item.status
        );
        // 【个人助手】【审批期限】即使调用者尚未刷新列表，过期申请也不允许执行
        anyhow::ensure!(
            item.expires_at.is_none_or(|time| time > Utc::now()),
            "申请已过期"
        );
        // 【子会话】【授权范围】实时审批仅对应正在等待的这一条调用
        if item.is_worker_review() {
            anyhow::ensure!(
                matches!(
                    &kind,
                    InboxResolutionKind::ApproveOnce
                        | InboxResolutionKind::Deny { .. }
                        | InboxResolutionKind::Dismiss
                ),
                "子会话只支持本次批准或拒绝"
            );
        }
        if let Some(action) = data.actions.get(item_id) {
            action.validate_resolution(&kind)?;
        }
        item.status = if matches!(kind, InboxResolutionKind::Dismiss) {
            NeedsYouStatus::Dismissed
        } else {
            NeedsYouStatus::Resolved
        };
        item.resolution = Some(InboxResolution {
            kind,
            resolved_by: resolved_by.trim().to_owned(),
            resolved_at: Utc::now(),
        });
        let updated = item.clone();
        self.save_file(&data)?;
        Ok(updated)
    }

    /// 按 `id` 查询单条条目（含已裁决历史）。
    pub fn get(&self, item_id: &str) -> Result<Option<NeedsYouItem>> {
        let data = self.load_file()?;
        Ok(data.items.into_iter().find(|i| i.id == item_id))
    }

    /// 【个人助手】【事务锁】无参数，返回跨进程排他锁。独立锁文件避免原子替换后锁住旧文件。
    pub(super) fn write_lock(&self) -> Result<std::fs::File> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("json.lock"))?;
        let start = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock)
                    if start.elapsed() < std::time::Duration::from_millis(150) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(error) => anyhow::bail!("收件箱暂时无法加锁：{error}"),
            }
        }
    }

    pub(super) fn load_file(&self) -> Result<InboxFile> {
        if !self.path.exists() {
            return Ok(InboxFile::default());
        }
        let raw = std::fs::read_to_string(&self.path)
            .with_context(|| format!("读取收件箱失败：{}", self.path.display()))?;
        let parsed: InboxFile = serde_json::from_str(&raw)
            .with_context(|| format!("解析收件箱 JSON 失败：{}", self.path.display()))?;
        Ok(parsed)
    }

    pub(super) fn save_file(&self, data: &InboxFile) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", generate_inbox_id()));
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut output = options.write(true).create_new(true).open(&tmp)?;
        serde_json::to_writer(&mut output, data)?;
        output.sync_all()?;
        drop(output);
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

pub(super) fn generate_inbox_id() -> String {
    let mut bytes = [0u8; 6];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    format!("ny-{}", hex::encode(bytes))
}

impl NeedsYouItem {
    /// 【子会话】【识别审批】返回当前待办是否对应挂起的 Worker 调用
    pub fn is_worker_review(&self) -> bool {
        matches!(&self.payload,NeedsYouKind::Approval {tool_name,..} if tool_name == "worker_permission")
    }
}

#[cfg(test)]
mod worker_review_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// 【子会话】【收件箱裁决】实时 Worker 审批只允许单次批准或拒绝，所有入口共享同一条记录
    #[test]
    fn worker_review_is_single_use_across_approval_entries() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("sai-worker-review-{stamp}.json"));
        let store = InboxStore::new(path.clone());
        let item = store
            .enqueue(NeedsYouItem {
                id: String::new(),
                bot_id: "bot".into(),
                bot_name: "Bot".into(),
                session_id: Some("bot_bot".into()),
                routine_id: None,
                title: "Worker approval".into(),
                detail: "Bash\nprintf test".into(),
                payload: NeedsYouKind::Approval {
                    tool_name: "worker_permission".into(),
                    target_summary: "w-1".into(),
                    irreversible: None,
                },
                status: NeedsYouStatus::Pending,
                created_at: Utc::now(),
                expires_at: None,
                resolution: None,
            })
            .unwrap();
        let scoped = store.resolve(
            &item.id,
            InboxResolutionKind::ApproveScoped {
                scope: GrantScope::Session {
                    session_id: "bot_bot".into(),
                },
            },
            "tui",
        );
        assert!(scoped.is_err());
        let resolved = store
            .resolve(&item.id, InboxResolutionKind::ApproveOnce, "wechat")
            .unwrap();
        assert_eq!(
            resolved.resolution.as_ref().map(|r| &r.kind),
            Some(&InboxResolutionKind::ApproveOnce)
        );
        assert!(
            store
                .resolve(&item.id, InboxResolutionKind::ApproveOnce, "web")
                .is_err()
        );
        let _ = std::fs::remove_file(path);
    }
}
