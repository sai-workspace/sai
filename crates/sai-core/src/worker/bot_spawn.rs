//! 【个人助手】【派发授权】终端与无头宿主共用的子代理权限上限和启动配额。

use super::{ResolvedAcpSpec, WorkerPermissionPolicy as Policy, worktree::WorktreeHandle};
use crate::kernel::{
    BuiltinLaunchConfig,
    personal::{
        BotExecutionGuard, BotPermissionMode, map_bot_permission_to_execution_mode,
        worker_quota::WorkerSlot,
    },
};
use anyhow::{Result, ensure};
use std::{path::Path, sync::Arc};

pub struct BotSpawn {
    parent: Arc<BotExecutionGuard>,
    slot: WorkerSlot,
    mode: BotPermissionMode,
    pub permission: Policy,
}

impl BotSpawn {
    /// 【个人助手】【预留启动】根据父级授权、存活数、实际后端和角色参数返回名额；未提交时自动退回。
    #[allow(clippy::too_many_arguments)]
    pub fn reserve(
        parent: Arc<BotExecutionGuard>,
        alive: usize,
        spec: &ResolvedAcpSpec,
        explicit_acp: Option<&str>,
        requested: Option<Policy>,
        role: Option<Policy>,
        readonly: bool,
        mode: Option<&str>,
        worktree: bool,
    ) -> Result<Self> {
        ensure!(
            alive < parent.max_concurrent_workers,
            "已达到当前 Bot 的并发上限"
        );
        ensure!(!parent.unattended, "无人值守任务不能派发子代理");
        // 1. 角色只能收紧授权，外部程序不能继承内置守卫
        let mode = inherited_mode(
            parent.policy.mode,
            readonly || matches!(role, Some(Policy::Readonly | Policy::Deny)),
            requested,
            mode,
        );
        ensure!(
            mode != BotPermissionMode::ReadOnly || !worktree,
            "只读子代理不能新建工作树"
        );
        ensure!(
            spec.is_builtin
                || (mode == BotPermissionMode::FullAccess
                    && explicit_acp == Some(spec.raw_cmd.as_str())),
            "该外部后端无法继承当前权限范围"
        );
        let permission = if requested == Some(Policy::Deny) || role == Some(Policy::Deny) {
            Policy::Deny
        } else if mode == BotPermissionMode::ReadOnly {
            Policy::Readonly
        } else {
            Policy::Ask
        };
        let slot = WorkerSlot::reserve(&parent)?;
        Ok(Self {
            parent,
            slot,
            mode,
            permission,
        })
    }

    /// 【个人助手】【子会话模式】根据内置后端标记返回运行模式，外部审批不自动放行。
    pub fn mode(&self, builtin: bool) -> &'static str {
        if builtin {
            map_bot_permission_to_execution_mode(self.mode).as_str()
        } else {
            "default"
        }
    }

    /// 【个人助手】【派生会话】按源目录、可选子范围和隔离工作树收紧启动配置，返回实际运行目录。
    pub fn apply(
        &self,
        launch: &mut BuiltinLaunchConfig,
        cwd: &str,
        scope: Option<&str>,
        tree: Option<&WorktreeHandle>,
    ) -> Result<String> {
        use crate::paths::canonicalize_clean;
        // 1. 映射仓库内的相对目录，不把子目录授权扩大到整个工作树
        let cwd = canonicalize_clean(Path::new(cwd))?;
        let source = canonicalize_clean(&cwd.join(scope.unwrap_or(".")))?;
        ensure!(
            source.starts_with(&cwd) && self.parent.inside(&cwd, &source),
            "子代理工作目录超出授权范围"
        );
        let root = if let Some(tree) = tree {
            let base = canonicalize_clean(&tree.worktree_path)?;
            let relative = source.strip_prefix(canonicalize_clean(&tree.source_repo)?)?;
            let root = canonicalize_clean(&base.join(relative))?;
            ensure!(
                root.starts_with(&base) && root == base.join(relative),
                "子代理工作树范围无效"
            );
            root
        } else {
            source
        };
        ensure!(root.is_dir(), "子代理工作目录无效");
        // 2. 子代理不继承档案、临时审批、外发渠道、控制桥接或父会话的自动允许记录
        let mut guard = (*self.parent).clone();
        guard.policy.mode = self.mode;
        guard.workspaces = vec![root.clone()];
        guard.policy.grants.clear();
        guard.task_key.clear();
        guard.bot_store = None;
        launch.default_mode = Some(map_bot_permission_to_execution_mode(self.mode));
        launch.worker_guard = Some(Arc::new(guard));
        launch.default_bot_id = None;
        launch.worker_bridge = None;
        launch.im_runtime = None;
        launch.worker_allowed_kinds.clear();
        Ok(root.to_string_lossy().into_owned())
    }

    /// 【个人助手】【确认派发】后端启动成功后提交预留名额，无返回值。
    pub fn commit(self) {
        self.slot.commit();
    }
}
/// 【子会话】【权限继承】按父级 parent、只读约束 readonly、显式策略 requested 和模式 mode 返回有效权限
fn inherited_mode(
    parent: BotPermissionMode,
    readonly: bool,
    requested: Option<Policy>,
    mode: Option<&str>,
) -> BotPermissionMode {
    use crate::kernel::agent::hooks::ExecutionMode;
    use BotPermissionMode::*;
    let mode = mode.and_then(ExecutionMode::parse);
    if readonly
        || parent == ReadOnly
        || mode == Some(ExecutionMode::Plan)
        || matches!(requested, Some(Policy::Readonly | Policy::Deny))
    {
        return ReadOnly;
    }
    if parent == Ask || requested == Some(Policy::Ask) || mode == Some(ExecutionMode::Default) {
        return Ask;
    }
    if parent == AcceptEdits || mode == Some(ExecutionMode::AcceptEdits) {
        return AcceptEdits;
    }
    FullAccess
}

#[cfg(test)]
mod inheritance_tests {
    use super::*;
    /// 【子会话】【权限回归】验证默认继承、手动收紧及禁止向上越权
    #[test]
    fn child_never_exceeds_parent() {
        use BotPermissionMode::*;
        for parent in [ReadOnly, Ask, AcceptEdits, FullAccess] {
            assert_eq!(inherited_mode(parent, false, None, None), parent);
            assert_eq!(
                inherited_mode(parent, false, Some(Policy::Auto), Some("yolo")),
                parent
            );
            assert_eq!(inherited_mode(parent, true, None, None), ReadOnly);
        }
        assert_eq!(
            inherited_mode(FullAccess, false, Some(Policy::Ask), None),
            Ask
        );
        assert_eq!(
            inherited_mode(FullAccess, false, None, Some("accept-edits")),
            AcceptEdits
        );
    }
}
