//! 【个人助手】【执行记录】同一 Bot 的宿主按计划窗口互斥认领，不能通过重启重放不确定的副作用。

use super::bot_store::{check_path, lock_file, write_atomic};
use super::headless_session::workspace;
use super::{BotProfile, BotRuntimeScheduler, HeadlessBotRunOutcome as Outcome, UpNextItem};
use crate::kernel::{BuiltinLaunchConfig, ai::LlmClient, jev::JevEvaluator};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Started,
    Failed,
    Skipped,
    AwaitingApproval,
    Completed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunReceipt {
    pub automation_id: String,
    pub scheduled_at: DateTime<Utc>,
    pub status: RunStatus,
    pub detail: String,
}

type Records = BTreeMap<String, RunReceipt>;

/// 【个人助手】【读取记录】按路径读取各计划最近一次认领；文件损坏时拒绝重建，以免重复执行。
fn load(path: &Path) -> Result<Records> {
    check_path(path, false)?;
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Records::new()),
        Err(error) => Err(error.into()),
    }
}

impl BotRuntimeScheduler {
    /// 【个人助手】【查询结果】按 Bot 编号返回每项计划的最近一次执行状态，不读取或启动其他助手。
    pub fn run_receipts(&self, bot: &str) -> Result<Vec<RunReceipt>> {
        let dir = self.bots.bot_runtime_dir(bot)?;
        check_path(&self.bots.bot_dir(bot)?, true)?;
        check_path(&dir, true)?;
        Ok(load(&dir.join("runs.json"))?.into_values().collect())
    }

    /// 【个人助手】【执行一轮】按显式 Bot、工作目录和内核配置执行本次到期计划，返回本轮新增的脱敏回执。
    pub async fn run_due_once(
        &self,
        bot: &str,
        cwd: &str,
        llm: Arc<dyn LlmClient>,
        launch: BuiltinLaunchConfig,
    ) -> Result<Vec<RunReceipt>> {
        let profile = self
            .bots
            .load_bot(bot)?
            .ok_or_else(|| anyhow::anyhow!("未找到 Bot `{bot}`"))?;
        let cwd = workspace(self, &profile, cwd)?;
        let now = Utc::now();
        let mut receipts = Vec::new();
        for due in Self::plans(profile.config, now)
            .into_iter()
            .filter(|d| d.next_fire_at <= now)
        {
            if let Some((receipt, _)) = self
                .execute_slot(&due, llm.clone(), launch.clone(), &cwd, None)
                .await?
            {
                receipts.push(receipt);
            }
        }
        Ok(receipts)
    }

    /// 【个人助手】【认领计划】接收候选计划和执行环境，在互斥锁内复核并持久化，再执行并记录结果；重复或失效返回空。
    pub(super) async fn execute_slot(
        &self,
        due: &UpNextItem,
        llm: Arc<dyn LlmClient>,
        launch: BuiltinLaunchConfig,
        cwd: &str,
        jev: Option<&dyn JevEvaluator>,
    ) -> Result<Option<(RunReceipt, Result<Outcome>)>> {
        // 1. 只在已有档案下创建内部文件，外部计划编号不参与路径拼接
        let home = self.bots.bot_dir(&due.bot_id)?;
        check_path(&home, true)?;
        ensure!(home.is_dir(), "Bot 不存在");
        let dir = self.bots.bot_runtime_dir(&due.bot_id)?;
        check_path(&dir, true)?;
        fs::create_dir_all(&dir)?;
        let _lock = lock_file(&dir.join(".runs.lock"))?;
        let profile = self
            .bots
            .load_bot(&due.bot_id)?
            .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
        let Some(current) = verify_slot(&profile, due)? else {
            return Ok(None);
        };
        let cwd = workspace(self, &profile, cwd)?;
        let path = dir.join("runs.json");
        let mut records = load(&path)?;
        let id = &current.automation_id;
        let previous = records.get(id).map(|r| r.scheduled_at);
        if previous.is_some_and(|slot| slot >= current.next_fire_at) {
            return Ok(None);
        }
        // 2. 先认领再调用模型。异常退出保留未确认标记，按原计划的下一窗口重新判断
        let mut receipt = RunReceipt {
            automation_id: id.clone(),
            scheduled_at: current.next_fire_at,
            status: RunStatus::Started,
            detail: "已认领，执行结果尚未确认，勿重复执行".into(),
        };
        records.insert(id.clone(), receipt.clone());
        write_atomic(&path, &serde_json::to_string(&records)?)?;
        let result = super::headless_exec::execute(
            self, &profile, &current, llm, launch, &cwd, jev, previous,
        )
        .await;
        let (status, detail) = match &result {
            Ok(Outcome::SkippedByWakeGate { .. } | Outcome::SkippedDisabled { .. }) => {
                (RunStatus::Skipped, "已跳过".into())
            }
            Ok(
                Outcome::LookAroundCompleted { summary, .. }
                | Outcome::RoutineCompleted { summary },
            ) => (RunStatus::Completed, summary.clone()),
            Ok(Outcome::AwaitingApproval { ids }) => (
                RunStatus::AwaitingApproval,
                format!("等待审批，尚未执行：{}", ids.join(", ")),
            ),
            Ok(Outcome::MemoryUpkeepCompleted { memory_chars, .. }) => (
                RunStatus::Completed,
                format!("已整理记忆，共 {memory_chars} 字符"),
            ),
            Err(err) => (RunStatus::Failed, err.to_string()),
        };
        receipt.status = status;
        receipt.detail = self
            .secrets
            .redact_output(&detail)
            .chars()
            .take(4096)
            .collect();
        records.insert(id.clone(), receipt.clone());
        write_atomic(&path, &serde_json::to_string(&records)?)?;
        Ok(Some((receipt, result)))
    }
}

/// 【个人助手】【计划复核】只认当前档案中相同类型、相同到期时刻的唯一计划，拒绝重名和保留编号。
fn verify_slot(profile: &BotProfile, due: &UpNextItem) -> Result<Option<UpNextItem>> {
    let mut ids = std::collections::HashSet::new();
    for task in &profile.config.automations {
        ensure!(
            !task.id.trim().is_empty()
                && !matches!(
                    task.id.as_str(),
                    "__memory_upkeep__" | "__look_around__" | "channel_direct"
                )
                && ids.insert(&task.id),
            "自动化计划编号重复或无效"
        );
    }
    let now = Utc::now();
    Ok(BotRuntimeScheduler::plans(profile.config.clone(), now)
        .into_iter()
        .find(|item| {
            item.automation_id == due.automation_id
                && item.kind == due.kind
                && item.next_fire_at == due.next_fire_at
                && item.next_fire_at <= now
        }))
}
