//! 【共享服务】【本机协议】短连接执行控制操作，长连接订阅会话，关闭连接本身不取消回合。
mod launch;
pub mod profile;
pub mod schedules;
pub mod wire;
pub use launch::Launch;
use sai_core::{
    WorkerRpcRequest, WorkerRpcResponse,
    acp::{ResolvedAcpSpec, SessionSummary},
};
use schedules::{ScheduleRequest, ScheduleResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize)]
pub enum Request {
    Status,
    Stop,
    Web,
    Bot(BotAction),
    Interrupt(String),
    List {
        root: Option<std::path::PathBuf>,
        cwd: Option<String>,
    },
    Schedule(Box<ScheduleRequest>),
    Worker {
        session_id: String,
        action: Box<WorkerAction>,
    },
    Open {
        spec: Box<ResolvedAcpSpec>,
        launch: Box<Launch>,
    },
}

#[derive(Serialize, Deserialize)]
pub enum BotAction {
    Start(String),
    Stop(String),
    List,
}

#[derive(Serialize, Deserialize)]
pub enum WorkerAction {
    Rpc(Box<WorkerRpcRequest>),
    Answer {
        worker_id: String,
        rpc_id: Value,
        option_id: Option<String>,
    },
    Configure {
        worker_id: String,
        session: String,
        key: String,
        value: String,
    },
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Status {
    pub pid: u32,
    pub version: String,
    pub web_port: u16,
    pub sessions: Vec<LiveSession>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct LiveSession {
    pub summary: SessionSummary,
    pub running: bool,
    pub pending: usize,
    pub workers: usize,
    pub clients: usize,
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Ready,
    Status(Status),
    List(Vec<SessionSummary>),
    Schedule(Box<ScheduleResponse>),
    Worker(Box<WorkerRpcResponse>),
    Bool(bool),
    Text(String),
    Error(String),
}
