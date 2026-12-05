//! 【内置内核】【会话运行时状态】封装单个内置会话的树状历史、模型/思考等级/执行模式、
//! 永久放行类别集合以及在途回合控制句柄（取消信号与 steer/followUp 双队列）。

pub mod hooks;
pub mod loop_runner;
pub mod prompt;

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use crate::kernel::ai::{LlmMessage, ModelSpec, ThinkingLevel};
use crate::kernel::session::SessionTree;

use hooks::ExecutionMode;

/// 单条排队或插话的在途用户输入项。
#[derive(Debug, Clone)]
pub struct QueuedPromptEntry {
    pub prompt_id: u64,
    pub message: LlmMessage,
}

/// 运行中回合共享的 `steer`（回合间插话）与 `follow_up`（停机前续跑）双队列。
#[derive(Default)]
pub struct TurnQueues {
    steering: Mutex<VecDeque<QueuedPromptEntry>>,
    follow_up: Mutex<VecDeque<QueuedPromptEntry>>,
}

impl TurnQueues {
    /// 压入一条运行中插话消息（将在当前工具批结束后立即注入模型）。
    pub fn push_steer(&self, entry: QueuedPromptEntry) {
        self.steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(entry);
    }

    /// 压入一条回合结束后的后续消息。
    #[allow(dead_code)]
    pub fn push_follow_up(&self, entry: QueuedPromptEntry) {
        self.follow_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(entry);
    }

    /// 取出全部待注入的插话消息。
    pub fn drain_steering(&self) -> Vec<QueuedPromptEntry> {
        let mut guard = self
            .steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    }

    /// 取出全部待续跑的 follow-up 消息。
    pub fn drain_follow_up(&self) -> Vec<QueuedPromptEntry> {
        let mut guard = self
            .follow_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    }

    /// 判断 `steer` 与 `follow_up` 两个队列是否均已清空。
    pub fn is_empty(&self) -> bool {
        let s_empty = self
            .steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
        let f_empty = self
            .follow_up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
        s_empty && f_empty
    }
}

/// 当前正在执行的单会话回合控制句柄。
#[derive(Clone)]
pub struct ActiveTurnHandle {
    pub cancel_tx: watch::Sender<bool>,
    pub queues: Arc<TurnQueues>,
}

/// 单个内置会话的完整内存状态。
pub struct BuiltinSession {
    pub tree: SessionTree,
    pub file_path: Option<PathBuf>,
    pub cwd: String,
    pub model: ModelSpec,
    pub thinking: ThinkingLevel,
    pub mode: ExecutionMode,
    pub always_allowed_kinds: HashSet<String>,
    pub active_turn: Option<ActiveTurnHandle>,
}

impl BuiltinSession {
    /// 构建指定初始执行模式的内置会话运行时实例。
    pub fn with_mode(
        tree: SessionTree,
        file_path: Option<PathBuf>,
        cwd: String,
        model: ModelSpec,
        thinking: ThinkingLevel,
        mode: ExecutionMode,
    ) -> Self {
        Self {
            tree,
            file_path,
            cwd,
            model,
            thinking,
            mode,
            always_allowed_kinds: HashSet::new(),
            active_turn: None,
        }
    }

    /// 取消当前在途回合（如存在）。
    pub fn cancel_active_turn(&self) {
        if let Some(turn) = &self.active_turn {
            let _ = turn.cancel_tx.send(true);
        }
    }
}
