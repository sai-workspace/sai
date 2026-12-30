//! 【并行会话】【后台时间线】侧栏仅查询标题，首次访问正文或修改时间线时还原全部内容。

use std::ops::{Deref, DerefMut};
use std::sync::LazyLock;

use crate::transcript::Transcript;

use super::archive::Archive;

type Restore = Box<dyn FnOnce() -> Transcript + Send + Sync>;

pub(crate) struct SlotTranscript {
    cached_title: Option<String>,
    discard_prediction: bool,
    inner: LazyLock<Transcript, Restore>,
}

impl SlotTranscript {
    /// 【并行会话】【停泊时间线】接收空闲会话的 transcript，返回可按需恢复的时间线。
    pub(in crate::app) fn idle(mut transcript: Transcript) -> Self {
        let Some(archive) = Archive::pack(&mut transcript) else {
            return transcript.into();
        };
        Self {
            cached_title: transcript.title.clone(),
            discard_prediction: false,
            inner: LazyLock::new(Box::new(move || {
                archive.restore(&mut transcript);
                transcript
            })),
        }
    }

    /// 【并行会话】【侧栏标题】返回当前标题切片，不为绘制侧栏解压正文。
    pub(in crate::app) fn title(&self) -> Option<&str> {
        match LazyLock::get(&self.inner) {
            Some(transcript) => transcript.title.as_deref(),
            None => self.cached_title.as_deref(),
        }
    }

    /// 【并行会话】【工具状态】仅为运行中工具查询返回时间线；压缩前已排除所有非终态工具，无需还原正文。
    pub(in crate::app) fn for_tool_status(&self) -> Option<&Transcript> {
        LazyLock::get(&self.inner)
    }

    /// 【输入预测】【取消后台建议】无参数，已压缩的会话在下次写入或切回时清除候选，避免解压全部历史。
    pub(in crate::app) fn invalidate_prediction(&mut self) {
        if let Some(transcript) = LazyLock::get_mut(&mut self.inner) {
            transcript.dismiss_prediction();
        } else {
            self.discard_prediction = true;
        }
    }

    /// 【并行会话】【切回前台】消费后台时间线，返回完整的原会话，不复制正文。
    pub(in crate::app) fn into_transcript(mut self) -> Transcript {
        std::mem::take(&mut *self)
    }

    /// 【并行会话】【压缩状态】测试时返回正文是否尚未解压，不触发还原。
    #[cfg(test)]
    pub(super) fn is_packed(&self) -> bool {
        LazyLock::get(&self.inner).is_none()
    }
}

impl From<Transcript> for SlotTranscript {
    /// 【并行会话】【保留原文】接收 transcript，返回可直接访问的未压缩时间线。
    fn from(transcript: Transcript) -> Self {
        Self {
            cached_title: None,
            discard_prediction: false,
            inner: LazyLock::from(transcript),
        }
    }
}

impl Deref for SlotTranscript {
    type Target = Transcript;

    /// 【并行会话】【读取正文】首次读取前还原所有消息，返回完整时间线引用。
    fn deref(&self) -> &Transcript {
        LazyLock::force(&self.inner)
    }
}

impl DerefMut for SlotTranscript {
    /// 【并行会话】【更新正文】写入迟到更新前还原所有消息，返回可修改的完整时间线引用。
    fn deref_mut(&mut self) -> &mut Transcript {
        let transcript = LazyLock::force_mut(&mut self.inner);
        if std::mem::take(&mut self.discard_prediction) {
            transcript.dismiss_prediction();
        }
        transcript
    }
}
