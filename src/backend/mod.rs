//! 【后端抽象】【统一客户端句柄】封装外部 ACP v1 子进程与进程内内置内核两种运行形态，
//! 向 `App` 与 `WorkerManager` 提供完全一致的命令下发、事件回传与优雅关闭契约。

use anyhow::Result;
use tokio::sync::mpsc;

use crate::acp::{AcpClient, AcpCommand, AcpEvent};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

/// 统一的 Agent 后端驱动句柄（屏蔽外置 ACP 子进程与进程内内置内核的传输差异）。
pub enum BackendHandle {
    /// 外部基于 stdio JSON-RPC 2.0 的标准 ACP v1 子进程后端
    External(AcpClient),
    /// 进程内原生运行的内置 Agent 内核后端
    Builtin(BuiltinBackend),
}

impl BackendHandle {
    /// 【后端抽象】【启动外部 ACP 子进程】以带环境变量方式拉起标准 ACP v1 后端子进程。
    ///
    /// 参数:
    /// - `program`: ACP 后端可执行程序
    /// - `args`: 命令行参数列表
    /// - `cwd`: 初始工作目录
    /// - `extra_env`: 注入给子进程的环境变量列表
    /// - `event_tx`: 异步事件发送端
    ///
    /// 返回:
    /// - 启动成功返回 `BackendHandle::External`
    pub fn spawn_external_with_env(
        program: String,
        args: Vec<String>,
        cwd: String,
        extra_env: Vec<(String, String)>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let client = AcpClient::spawn_with_env(program, args, cwd, extra_env, event_tx)?;
        Ok(Self::External(client))
    }

    /// 【后端抽象】【启动进程内内置内核】在当前 Tokio 运行时中直接启动内置 Agent 内核任务。
    ///
    /// 参数:
    /// - `cwd`: 初始工作目录
    /// - `extra_env`: 透传给内置 `bash` 工具的环境变量列表（如本地控制端口鉴权信息）
    /// - `launch`: 内置内核启动覆盖配置（默认供应商、模型、会话目录等）
    /// - `event_tx`: 异步事件发送端
    ///
    /// 返回:
    /// - 启动成功返回 `BackendHandle::Builtin`
    pub fn spawn_builtin(
        cwd: String,
        extra_env: Vec<(String, String)>,
        launch: BuiltinLaunchConfig,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let backend = BuiltinBackend::spawn(cwd, extra_env, launch, event_tx)?;
        Ok(Self::Builtin(backend))
    }

    /// 向后端异步投递一条协议命令（非阻塞）。
    ///
    /// 参数:
    /// - `cmd`: 待发送的 `AcpCommand`
    pub fn send(&self, cmd: AcpCommand) {
        match self {
            Self::External(client) => client.send(cmd),
            Self::Builtin(backend) => backend.send(cmd),
        }
    }

    /// 优雅关闭后端实例并释放关联子进程或后台异步任务。
    pub async fn shutdown(&self) {
        match self {
            Self::External(client) => client.shutdown().await,
            Self::Builtin(backend) => backend.shutdown().await,
        }
    }

    /// 判断当前后端句柄是否为进程内运行的内置 Agent 内核。
    ///
    /// 返回:
    /// - 内置内核返回 `true`，外部 ACP 子进程返回 `false`
    pub fn is_builtin(&self) -> bool {
        matches!(self, Self::Builtin(_))
    }

    /// 构造测试专用模拟句柄，仅转发命令到测试接收通道。
    #[cfg(test)]
    pub fn dummy_for_test(cmd_tx: mpsc::UnboundedSender<AcpCommand>) -> Self {
        Self::External(AcpClient::dummy_for_test(cmd_tx))
    }
}

impl From<AcpClient> for BackendHandle {
    fn from(client: AcpClient) -> Self {
        Self::External(client)
    }
}
