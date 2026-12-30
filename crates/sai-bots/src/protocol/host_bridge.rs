//! 【远程网关】【多宿主实时会话双向桥接协议】定义 `Winc` / `sai-tui` 等本地桌面或终端宿主
//! 与 `sai daemon` 之间经本机回环控制面 WebSocket（`/api/v1/control/host-bridge`）交换的线协议帧，
//! 支持任意后端（`builtin` / `agy` / `codex` / `claude`）活跃会话镜像与双向指令下发。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::stream::{ClientImagePayload, ElicitationRequestDto, PermissionRequestDto};

/// 外部宿主（`winc` / `sai-tui`）发往 `sai daemon` 的上行会话状态与事件镜像帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostBridgeUpstream {
    /// 宿主握手声明自身类别（如 `"winc"` / `"sai-tui"`）
    Hello { host_kind: String },
    /// 注册或增量同步单个活跃会话的元数据与运行态（支持运行中 / 待输入 / 切换模型或标题）
    SessionSync {
        session_id: String,
        backend: String,
        cwd: String,
        title: String,
        running: bool,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        mode: Option<String>,
    },
    /// 宿主本地用户刚向该会话发送了一条提示词
    UserPrompt {
        session_id: String,
        backend: String,
        cwd: String,
        text: String,
        #[serde(default)]
        image_labels: Vec<String>,
    },
    /// 助手增量文本输出
    AgentChunk { session_id: String, text: String },
    /// 助手增量思考输出
    ThoughtChunk { session_id: String, text: String },
    /// 【上下文压缩】【宿主镜像】仅同步分割线位置，不传输压缩摘要。
    ContextCompacted { session_id: String },
    /// 会话标题变更
    TitleUpdated { session_id: String, title: String },
    /// 会话进入待权限审批状态
    PermissionRequested {
        session_id: String,
        backend: String,
        cwd: String,
        request: PermissionRequestDto,
    },
    /// 会话进入待用户回答提问状态
    ElicitationRequested {
        session_id: String,
        backend: String,
        cwd: String,
        request: ElicitationRequestDto,
    },
    /// 当前生成回合结束（恢复待输入空闲态）
    PromptFinished {
        session_id: String,
        stop_reason: String,
    },
    /// 会话报告错误
    Error { session_id: String, message: String },
    /// 宿主关闭或移除了该会话标签页
    SessionClosed { session_id: String },
}

/// `sai daemon`（Bot 协调器或移动端）向外部宿主下发的实时控制指令帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostBridgeDownstream {
    /// 向指定会话投递新提示词或运行中 Steer 插话
    Prompt {
        session_id: String,
        backend: String,
        text: String,
        #[serde(default)]
        images: Vec<ClientImagePayload>,
        #[serde(default)]
        steer: bool,
    },
    /// 中断指定会话的当前生成回合
    Cancel { session_id: String, backend: String },
    /// 放行或拒绝指定会话的挂起权限审批
    AnswerPermission {
        session_id: String,
        backend: String,
        rpc_id: Value,
        #[serde(default)]
        option_id: Option<String>,
    },
    /// 回答或取消指定会话的挂起提问表单
    AnswerElicitation {
        session_id: String,
        backend: String,
        rpc_id: Value,
        action: String,
        #[serde(default)]
        content: Option<Value>,
    },
    /// 切换指定会话的配置项（模型 / 思考深度等）
    SetConfigOption {
        session_id: String,
        backend: String,
        config_id: String,
        value: String,
    },
    /// 切换指定会话的执行模式
    SetMode {
        session_id: String,
        backend: String,
        mode_id: String,
    },
}
