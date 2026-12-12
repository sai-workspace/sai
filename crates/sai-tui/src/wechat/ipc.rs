//! 【微信接入】【本地 IPC 协议】定义 `agy-tui` 客户端与 `agy-tui wechat daemon` 守护进程之间
//! 基于 `127.0.0.1` JSON-lines 传输的消息结构。

use std::path::PathBuf;

use sai_core::kernel::tools::im::ImFileKind;
use serde::{Deserialize, Serialize};

use crate::clipboard::LoadedImage;

/// 单个 `agy-tui` 会话当前所处的交互活动状态（用于 `/ls` 展示与多卡防串台判定）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceActivity {
    #[default]
    Idle,
    Busy,
    WaitingPermission,
    WaitingElicitation,
    WaitingDialog,
}

impl InstanceActivity {
    /// 返回用于在微信 `/ls` 列表中展示的状态标签。
    ///
    /// 返回:
    /// - 简短中文状态标签
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Busy => "运行中",
            Self::WaitingPermission => "等待权限",
            Self::WaitingElicitation => "等待提问",
            Self::WaitingDialog => "等待选择",
        }
    }

    /// 判断当前实例是否正在等待用户审批权限或回答提问。
    ///
    /// 返回:
    /// - 处于等待卡片回复状态时返回 `true`
    pub const fn is_waiting_card(self) -> bool {
        matches!(self, Self::WaitingPermission | Self::WaitingElicitation)
    }

    /// 判断当前实例是否正在等待微信文本交互菜单回复（如选模型、切会话、选工作区）。
    ///
    /// 返回:
    /// - 处于等待交互菜单回复状态时返回 `true`
    pub const fn is_waiting_dialog(self) -> bool {
        matches!(self, Self::WaitingDialog)
    }
}

/// 实例经由 Broker 发往微信的消息类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundKind {
    TurnReply,
    PermissionCard,
    ElicitationCard,
}

/// 通过本地 IPC 传递的已解密图片载荷（与 `LoadedImage` 一一对应）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferredImage {
    pub mime_type: String,
    pub byte_len: usize,
    pub base64_data: String,
    pub path: Option<String>,
}

impl From<LoadedImage> for TransferredImage {
    fn from(img: LoadedImage) -> Self {
        Self {
            mime_type: img.mime_type,
            byte_len: img.byte_len,
            base64_data: img.base64_data,
            path: img.path.map(|p| p.to_string_lossy().into_owned()),
        }
    }
}

impl From<TransferredImage> for LoadedImage {
    fn from(img: TransferredImage) -> Self {
        Self {
            mime_type: img.mime_type,
            byte_len: img.byte_len,
            base64_data: img.base64_data,
            path: img.path.map(PathBuf::from),
        }
    }
}

/// `agy-tui` 客户端发往本地微信 Broker 守护进程的协议帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientToBroker {
    /// 首帧鉴权并注册当前 `agy-tui` 实例元信息
    Register {
        token: String,
        cwd: String,
        project_name: String,
        session_id: Option<String>,
        title: Option<String>,
        #[serde(default)]
        model: Option<String>,
        activity: InstanceActivity,
    },
    /// 同步工作区、模型、会话 ID、标题或活动状态变更（空闲/运行/等待权限/等待提问/等待选择）
    UpdateState {
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        project_name: Option<String>,
        session_id: Option<String>,
        title: Option<String>,
        #[serde(default)]
        model: Option<String>,
        activity: InstanceActivity,
    },
    /// 请求 Broker 将本轮末条正文、权限卡或提问卡带实例标识推送到微信
    SendOutbound {
        kind: OutboundKind,
        text: String,
    },
    /// 回复指定微信用户的即时反馈（如权限审批回执、提问纠错提示，不抢占最近会话焦点）
    SendDirect {
        to_user_id: String,
        context_token: Option<String>,
        text: String,
    },
    /// 发送当前会话指定的本地文件，不回退到最近联系人
    SendFileDirect {
        to_user_id: String,
        context_token: Option<String>,
        path: PathBuf,
        caption: Option<String>,
        #[serde(default)]
        kind: ImFileKind,
    },
    /// 客户端心跳探活帧（守护立即回复 `Pong`）
    Ping,
    /// 通知守护立即从磁盘热重载最新 `account.json`（扫码重登录后免重启生效）
    ReloadAccount,
    /// 客户端主动注销断开
    Unregister,
}

/// 本地微信 Broker 守护进程发往 `agy-tui` 客户端的协议帧。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokerToClient {
    /// 注册成功并下发分配的稳定短编号 `#instance_id`
    Registered {
        instance_id: u32,
        account_id: String,
        peer_user_id: Option<String>,
    },
    /// 心跳应答帧
    Pong,
    /// 守护运行状态变更通知（如微信会话过期 -14、连续断网或自动恢复）
    DaemonStatus {
        #[serde(default)]
        healthy: bool,
        expired: bool,
        #[serde(default)]
        account_id: Option<String>,
        message: String,
    },
    /// 路由给本实例的微信入站消息（文本已剥离定向前缀并保持原样，图片已合并 `/end` 暂存）
    Inbound {
        from_user_id: String,
        context_token: Option<String>,
        text: String,
        images: Vec<TransferredImage>,
    },
    /// 出站发送错误反馈
    OutboundError {
        error: String,
    },
}

/// 从工作目录路径提取简洁项目名（供微信端 `[#1 agy-tui]` 与 `/ls` 展示）。
///
/// 参数:
/// - `cwd`: 工作目录字符串
///
/// 返回:
/// - 末级目录名，无法提取时返回 `"session"`
pub fn project_name_from_cwd(cwd: &str) -> String {
    std::path::Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("session")
        .to_string()
}
