//! 【个人助手】【恢复计划审批】仅消费当前执行记录引用的收件箱决议，不把模型输出或普通消息当作授权。

use super::approvals::PendingAction;
use super::headless_session::HeadlessSession;
use super::{
    AutomationKind, BotConfig, BotProfile, BotRuntimeScheduler, InboxResolutionKind as Decision,
    NeedsYouItem, NeedsYouStatus, RunReceipt, RunStatus, UpNextItem,
};
use crate::kernel::tools::background::BackgroundTaskStatus;
use crate::kernel::tools::shell::ShellSpec;
use crate::kernel::{BuiltinLaunchConfig, agent::resume_approved_action, ai::LlmClient};
use anyhow::{Result, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc, time::Duration};

/// 【个人助手】【审批关联】只记录任务来源、申请编号和已脱敏的结果，不复制指令与工具参数。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalBatch {
    task: String,
    cwd: String,
    scope: String,
    pending: Vec<(String, String)>,
    outputs: Vec<String>,
    failed: bool,
}

impl RunReceipt {
    /// 【个人助手】【恢复目录】无参数，仅对尚未结算的审批返回原工作目录，不授予目录访问权限。
    pub fn approval_directory(&self) -> Option<&Path> {
        match (&self.status, &self.approval) {
            (RunStatus::AwaitingApproval, Some(batch)) => Some(Path::new(&batch.cwd)),
            _ => None,
        }
    }

    /// 【个人助手】【核对申请】按计划、任务和完整编号判断同一 Bot 的 item 是否属于本批未结算申请，仅供界面定位。
    pub fn references_approval(&self, item: &NeedsYouItem) -> bool {
        self.status == RunStatus::AwaitingApproval
            && item.routine_id.as_ref() == Some(&self.automation_id)
            && self.approval.as_ref().is_some_and(|batch| {
                item.session_id.as_ref() == Some(&batch.task)
                    && batch.pending.iter().any(|(id, _)| id == &item.id)
            })
    }
}

/// 【个人助手】【任务快照】接收原始配置、计划编号和命令解释器，返回独立于其他计划完成时间的配置指纹。
fn scope(config: &BotConfig, id: &str, shell: &ShellSpec) -> Result<String> {
    let mut plans = config.automations.iter().filter(|plan| plan.id == id);
    let plan = plans
        .next()
        .ok_or_else(|| anyhow::anyhow!("原计划已移除"))?;
    ensure!(
        plans.next().is_none() && plan.enabled,
        "原计划已停用或存在重名"
    );
    let snapshot = serde_json::to_vec(&(
        &config.id,
        config.created_at,
        &config.backend,
        &config.workspaces,
        config.role_mode,
        config.permission_mode,
        plan,
        &shell.program,
        &shell.args,
    ))?;
    Ok(hex::encode(Sha256::digest(snapshot)))
}

impl ApprovalBatch {
    /// 【个人助手】【关联审批】按档案、计划、会话和工作目录提取本轮的真实申请，没有审批时返回空。
    pub(super) fn collect(
        scheduler: &BotRuntimeScheduler,
        profile: &BotProfile,
        due: &UpNextItem,
        sid: &str,
        cwd: &str,
        shell: &ShellSpec,
    ) -> Result<Option<Self>> {
        let inbox = scheduler.inbox.load_file()?;
        let mut pending = Vec::new();
        for item in inbox
            .items
            .iter()
            .filter(|i| i.bot_id == due.bot_id && i.session_id.as_deref() == Some(sid))
        {
            let Some(action) = inbox.actions.get(&item.id) else {
                continue;
            };
            ensure!(
                action.task == sid
                    && action.routine.as_ref() == Some(&due.automation_id)
                    && action.cwd == Path::new(cwd)
                    && action.profile == due.kind.forced_run_profile(),
                "审批与计划不匹配"
            );
            // 【个人助手】【冻结申请】只保存原调用的指纹，防止待审期间参数被替换
            pending.push((
                item.id.clone(),
                hex::encode(Sha256::digest(serde_json::to_vec(action)?)),
            ));
        }
        if pending.is_empty() {
            return Ok(None);
        }
        ensure!(
            due.kind == AutomationKind::Routine,
            "只读巡检与记忆整理不恢复外部操作"
        );
        Ok(Some(Self {
            task: sid.into(),
            cwd: cwd.into(),
            scope: scope(&profile.config, &due.automation_id, shell)?,
            pending,
            outputs: Vec::new(),
            failed: false,
        }))
    }

    /// 【个人助手】【审批进度】无参数，返回尚未执行的申请编号和已结算操作的摘要。
    pub(super) fn summary(&self) -> String {
        let mut lines = Vec::new();
        if !self.pending.is_empty() {
            let ids = self
                .pending
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>();
            lines.push(format!("等待审批，尚未执行：{}", ids.join(", ")));
        }
        lines.extend(self.outputs.iter().cloned());
        lines.join("\n")
    }

    /// 【个人助手】【恢复操作】接收已加锁的计划、Bot 和本地执行环境，逐项检查决议；仅当回执改变时返回真。
    pub(super) async fn resume(
        &mut self,
        scheduler: &BotRuntimeScheduler,
        bot: &str,
        run: &mut RunReceipt,
        cwd: &str,
        llm: Arc<dyn LlmClient>,
        launch: BuiltinLaunchConfig,
    ) -> Result<bool> {
        // 1. 不消费其他宿主的审批，也不按例行任务名称猜测原申请
        ensure!(
            self.cwd == cwd,
            "计划 {} 的审批属于其他目录，请从原工作目录恢复",
            run.automation_id
        );
        let profile = scheduler
            .bots
            .load_bot(bot)?
            .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
        let inbox = scheduler.inbox.load_file()?;
        let mut changed = false;
        for (id, expected) in self.pending.clone() {
            let item = inbox.items.iter().find(|i| i.id == id && i.bot_id == bot);
            if item.is_some_and(|i| {
                i.status == NeedsYouStatus::Pending && i.expires_at.is_some_and(|d| d > Utc::now())
            }) {
                continue;
            }
            // 2. 一次只处理一个原始调用，不复用其他任务的工具上下文或后台通道
            let result = match (item, inbox.actions.get(&id)) {
                (Some(_), Some(action)) if action.claimed => {
                    Err(anyhow::anyhow!("该操作已认领，结果未确认，请勿重试"))
                }
                (Some(_), Some(action))
                    if hex::encode(Sha256::digest(serde_json::to_vec(action)?)) != expected =>
                {
                    Err(anyhow::anyhow!("原始操作已变化，未执行"))
                }
                (Some(item), Some(action)) => {
                    self.execute(
                        scheduler,
                        &profile,
                        &run.automation_id,
                        item,
                        action,
                        llm.clone(),
                        launch.clone(),
                    )
                    .await
                }
                _ => Err(anyhow::anyhow!("原审批不存在，未执行")),
            };
            self.pending.retain(|(entry, _)| entry != &id);
            let message = result.unwrap_or_else(|error| {
                self.failed = true;
                format!("{id}：{error}")
            });
            self.outputs.push(
                scheduler
                    .secrets
                    .redact_output(&message)
                    .chars()
                    .take(4096)
                    .collect(),
            );
            changed = true;
        }
        if !changed {
            return Ok(false);
        }
        // 3. 全部批准且工具均已完成才提交计划完成时间，结果不明时不自动重试
        if self.pending.is_empty() {
            if !self.failed
                && let Err(error) =
                    scheduler.complete_plan(profile.config, &run.automation_id, Utc::now())
            {
                self.failed = true;
                self.outputs
                    .insert(0, format!("操作已执行，但计划未结算，请勿重试：{error}"));
            }
            run.status = if self.failed {
                RunStatus::Failed
            } else {
                RunStatus::Completed
            };
        }
        run.detail = scheduler
            .secrets
            .redact_output(&self.summary())
            .chars()
            .take(4096)
            .collect();
        Ok(true)
    }

    /// 【个人助手】【执行审批】接收本地宿主、当前配置、原计划和申请，返回最终工具回执；没有有效授权时拒绝执行。
    #[allow(clippy::too_many_arguments)]
    async fn execute(
        &self,
        scheduler: &BotRuntimeScheduler,
        profile: &BotProfile,
        routine: &str,
        item: &NeedsYouItem,
        expected: &PendingAction,
        llm: Arc<dyn LlmClient>,
        launch: BuiltinLaunchConfig,
    ) -> Result<String> {
        let config = &profile.config;
        let id = &item.id;
        ensure!(
            item.session_id.as_ref() == Some(&self.task)
                && expected.task == self.task
                && item.routine_id.as_deref() == Some(routine)
                && expected.routine == item.routine_id
                && expected.cwd == Path::new(&self.cwd)
                && !item.is_worker_review(),
            "审批来源不匹配，未执行"
        );
        ensure!(
            item.expires_at.is_some_and(|at| at > Utc::now()),
            "审批已过期，未执行"
        );
        ensure!(
            item.status == NeedsYouStatus::Resolved
                && item.resolution.as_ref().is_some_and(|r| matches!(
                    r.kind,
                    Decision::ApproveOnce | Decision::ApproveScoped { .. }
                )),
            "审批已拒绝或忽略，未执行"
        );
        ensure!(
            matches!(
                expected.tool.as_str(),
                "read"
                    | "ls"
                    | "find"
                    | "grep"
                    | "web_fetch"
                    | "web_search"
                    | "write"
                    | "edit"
                    | "apply_patch"
                    | "bash"
            ),
            "该工具不能在计划中恢复"
        );
        let mut session = HeadlessSession::new(
            scheduler,
            profile,
            AutomationKind::Routine,
            Some(routine.into()),
            llm,
            launch,
            &self.cwd,
        )?;
        ensure!(
            scope(config, routine, &session.runtime.config.agent_shell())? == self.scope,
            "原计划或授权范围已变化，未执行"
        );
        let action = scheduler
            .inbox
            .claim_action(&config.id, id)?
            .ok_or_else(|| anyhow::anyhow!("审批已失效或已认领，未重复执行"))?;
        let mut original = expected.clone();
        original.claimed = true;
        ensure!(action == original, "原始操作已变化，未执行");
        // 【个人助手】【结果通道】此处不启动模型，不把命令输出当作下一轮输入
        let (manager, mut receipts) = session.runtime.background_tasks.with_receipts();
        session.runtime.background_tasks = manager;
        session.events.close();
        let execution = resume_approved_action(
            &session.runtime,
            &session.session,
            &session.sid,
            scheduler,
            config,
            id,
            action,
        );
        let result = match execution.await {
            Ok(None) => {
                let limit = expected.args["timeout"]
                    .as_f64()
                    .unwrap_or(3600.0)
                    .clamp(1.0, 86400.0);
                let wait =
                    tokio::time::timeout(Duration::from_secs_f64(limit + 5.0), receipts.recv())
                        .await;
                match wait {
                    Ok(Some(done))
                        if done.session_id == session.sid
                            && done.call_id == format!("bot_exec_{id}")
                            && done.name == expected.tool =>
                    {
                        let output = format!(
                            "{} {}\n{}",
                            done.call_id,
                            done.status.as_label(),
                            scheduler.secrets.redact_output(&done.tail_output)
                        );
                        if matches!(
                            done.status,
                            BackgroundTaskStatus::Completed { exit_code: 0 }
                        ) {
                            Ok(output)
                        } else {
                            Err(anyhow::anyhow!(output))
                        }
                    }
                    _ => Err(anyhow::anyhow!(
                        "未收到对应命令的最终回执，结果未确认，勿重复执行"
                    )),
                }
            }
            Ok(Some(text)) => Ok(text),
            Err(error) => Err(error),
        };
        session.runtime.background_tasks.stop_all().await;
        result
    }
}
