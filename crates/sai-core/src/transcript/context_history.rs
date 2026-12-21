//! 【会话】【上下文历史】记录每次模型请求后的上下文占用与窗口容量，供趋势曲线与悬停详情使用。

/// 单次请求后的上下文占用快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextHistoryPoint {
    /// 本次请求对应的上下文窗口上限
    pub window_tokens: u64,
    /// 本次请求实际使用的上下文 Token 数
    pub used_tokens: u64,
}

/// 单个会话保留的上下文历史点上限，避免长会话无限增长。
pub const MAX_CONTEXT_HISTORY_POINTS: usize = 512;

impl super::Transcript {
    /// 【会话】【记录上下文】接收本次请求使用的 Token 数与窗口上限，去重追加历史点，无返回值。
    ///
    /// 参数:
    /// - `used`: 本次请求使用的上下文 Token 数
    /// - `window`: 本次请求对应的上下文窗口上限
    ///
    /// 返回:
    /// - 无返回值
    pub fn record_context_usage(&mut self, used: u64, window: u64) {
        if used == 0 {
            return;
        }
        // 1. 同一请求重复上报相同用量时仅更新窗口值，避免曲线出现重复平点
        if let Some(last) = self.context_history.last_mut()
            && last.used_tokens == used
        {
            if window > 0 {
                last.window_tokens = window;
            }
            return;
        }
        // 2. 追加新历史点并裁剪最早记录
        self.context_history.push(ContextHistoryPoint {
            window_tokens: window,
            used_tokens: used,
        });
        if self.context_history.len() > MAX_CONTEXT_HISTORY_POINTS {
            let drop = self.context_history.len() - MAX_CONTEXT_HISTORY_POINTS;
            self.context_history.drain(0..drop);
        }
    }

    /// 【会话】【清空上下文】清空当前会话的上下文历史点，无返回值。
    pub fn clear_context_history(&mut self) {
        self.context_history.clear();
    }
}
