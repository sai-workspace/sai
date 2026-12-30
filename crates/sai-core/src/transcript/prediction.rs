//! 【输入预测】【会话状态】候选只随当前会话保存在内存，不写入时间线和输入历史。

use super::{Transcript, TurnUsage};

#[derive(Default, Debug, Clone)]
pub(super) enum InputPrediction {
    #[default]
    Idle,
    Waiting(u64),
    Ready(String),
}

impl Transcript {
    /// 【输入预测】【登记回合】按模型 model、停止原因 reason 和用量 usage 收尾，只有正常完成的 prompt_id 能接收建议。
    pub fn finish_prompt_turn(
        &mut self,
        prompt_id: u64,
        model: &str,
        reason: &str,
        usage: Option<&TurnUsage>,
    ) {
        self.finish_turn(model, reason, usage);
        self.prediction = if prompt_id != 0 && reason == "end_turn" {
            InputPrediction::Waiting(prompt_id)
        } else {
            InputPrediction::Idle
        };
    }

    /// 【输入预测】【接收候选】仅接收当前等待的 prompt_id 对应的 text，重复或迟到结果直接忽略。
    pub fn receive_prediction(&mut self, prompt_id: u64, text: String) {
        if matches!(self.prediction, InputPrediction::Waiting(id) if id == prompt_id)
            && self.turn_started.is_none()
            && !text.trim().is_empty()
        {
            self.prediction = InputPrediction::Ready(text);
        }
    }

    /// 【输入预测】【读取预览】无参数，返回可供输入框绘制的候选文本。
    pub fn input_prediction(&self) -> Option<&str> {
        match &self.prediction {
            InputPrediction::Ready(text) => Some(text),
            _ => None,
        }
    }

    /// 【输入预测】【丢弃预览】无参数，清除候选及等待状态，返回此前是否已有可见候选。
    pub fn dismiss_prediction(&mut self) -> bool {
        matches!(
            std::mem::take(&mut self.prediction),
            InputPrediction::Ready(_)
        )
    }
}
