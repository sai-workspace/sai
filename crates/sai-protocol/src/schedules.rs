//! 【计划值守】【协议定义】定义显式计划执行、停止、重连查询和终态快照的客户端/服务端消息。
//! 本模块只承载可序列化的边界数据，不读取真实配置，也不自行触发任何计划。

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use sai_core::kernel::personal::{BotConfig, RunReceipt};
use serde::{Deserialize, Serialize};

use crate::Launch;

/// 【计划值守】【请求】客户端显式发起的计划执行、停止与查询请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ScheduleRequest {
    /// 【计划值守】【启动】按已确认的 Bot 配置快照、工作目录和值守模式启动后台任务
    Start {
        /// 目标 Bot 标识，必须与配置中的 id 一致
        bot: String,
        /// 客户端已确认的 Bot 配置快照，服务端启动前重新复核
        config: BotConfig,
        /// 显式授权的规范本地工作目录
        cwd: PathBuf,
        /// 是否持续值守；false 表示只执行一轮后进入终态
        watch: bool,
        /// 启动配置覆盖项，由服务端还原为内置内核配置
        launch: Launch,
    },
    /// 【计划值守】【查询】按 Bot 查询当前或最近一次后台任务快照，支持重连和读取终态
    Status {
        /// 目标 Bot 标识
        bot: String,
    },
    /// 【计划值守】【停止】请求在安全边界停止指定 Bot 的后台任务，不中断已认领执行
    Stop {
        /// 目标 Bot 标识
        bot: String,
        /// 可选任务代次；提供时只停止同一代次，避免旧监控误停新启动的任务
        #[serde(default)]
        job_id: Option<String>,
    },
    /// 【计划值守】【等待】等待任务版本 revision 发生变化或进入终态，超时返回当前快照
    Wait {
        /// 目标 Bot 标识
        bot: String,
        /// 客户端已知的快照版本号
        revision: u64,
        /// 服务端最长等待毫秒数，服务端会限制上限
        timeout_ms: u64,
        /// 可选任务代次；提供时只等待同一代次，代次变化返回空快照
        #[serde(default)]
        job_id: Option<String>,
    },
    /// 【计划值守】【列表】列出服务端当前保留的全部任务快照，便于客户端重连发现
    Jobs,
}

/// 【计划值守】【状态】后台任务的生命周期阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleState {
    /// 正在按计划执行或等待下一轮
    Running,
    /// 已收到停止请求，等待当前轮安全结算
    Stopping,
    /// 已停止（值守任务停止或单轮任务被停止）
    Stopped,
    /// 单轮任务正常结束
    Completed,
    /// 任务因复核、目录或执行错误终止
    Failed,
}

impl ScheduleState {
    /// 【计划值守】【终态判断】无参数，返回该状态是否已经终止且不会再执行新计划。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Completed | Self::Failed)
    }

    /// 【计划值守】【活动判断】无参数，返回该状态是否仍属于活动任务。
    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

/// 【计划值守】【快照】单个 Bot 后台任务的可查询状态，包含最新一轮脱敏回执和错误摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleJobSnapshot {
    /// 目标 Bot 标识
    pub bot: String,
    /// 本次后台任务代次，跨重启或重复启动后变化，用于绑定停止与等待
    #[serde(default)]
    pub job_id: String,
    /// 任务绑定的规范工作目录
    pub cwd: PathBuf,
    /// 是否为持续值守任务
    pub watch: bool,
    /// 当前生命周期状态
    pub state: ScheduleState,
    /// 任意状态或回执变化的单调版本号
    #[serde(default)]
    pub revision: u64,
    /// 回执批次变化的单调版本号，用于避免重复展示同一批回执
    #[serde(default)]
    pub receipts_revision: u64,
    /// 最近一次向客户端交付的回执批次，失败明细已由内核脱敏
    #[serde(default)]
    pub receipts: Vec<RunReceipt>,
    /// 任务进入 Failed 时保存的脱敏错误摘要
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 快照最近更新时间
    pub updated_at: DateTime<Utc>,
}

impl ScheduleJobSnapshot {
    /// 【计划值守】【终态判断】无参数，返回任务快照是否已进入终态。
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    /// 【计划值守】【活动判断】无参数，返回任务快照是否仍可继续执行。
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }
}

/// 【计划值守】【响应】服务端对请求的统一回复。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleResponse {
    /// 【计划值守】【单任务】启动、停止、状态或等待请求返回的单个任务快照；不存在时为 None
    Snapshot {
        /// 查询到的任务快照
        job: Option<ScheduleJobSnapshot>,
    },
    /// 【计划值守】【任务列表】Jobs 请求返回的全部保留快照
    Jobs {
        /// 按 Bot 标识排序的任务快照
        jobs: Vec<ScheduleJobSnapshot>,
    },
}

impl ScheduleResponse {
    /// 【计划值守】【取出快照】消费响应，返回单任务快照；列表响应返回 None。
    pub fn into_snapshot(self) -> Option<ScheduleJobSnapshot> {
        match self {
            Self::Snapshot { job } => job,
            Self::Jobs { .. } => None,
        }
    }
}
