//! 【会话】【用户消息】保留发送时间，历史消息缺少时间时不使用回放时间。

use super::{Entry, EntryKind, ImageChip, Transcript, format};
use crate::acp::ToolImage;

impl Transcript {
    /// 【会话】【发送时间】接收消息编号 id，返回发送时的 Unix 毫秒数，旧记录可能为空。
    pub fn user_sent_at(&self, id: u64) -> Option<i64> {
        self.user_times.get(&id).copied()
    }

    /// 【会话】【时间标签】接收消息编号 id，返回本地时区的时分，未知时间保持为空。
    pub fn user_time_label(&self, id: u64) -> Option<String> {
        let utc = chrono::DateTime::from_timestamp_millis(self.user_sent_at(id)?)?;
        Some(
            utc.with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string(),
        )
    }

    /// 【会话】【发送消息】接收正文 text 和附件 images，在本地发送时记录时间，无返回值。
    pub fn push_user(&mut self, text: String, images: Vec<ImageChip>) {
        self.push_user_at_with_steer(
            text,
            images,
            Some(chrono::Utc::now().timestamp_millis()),
            false,
        );
    }

    /// 【会话】【写入插话】写入当前回合执行期间并发插入的用户引导消息并标记为 steer，无返回值。
    pub fn push_steer_user(&mut self, text: String, images: Vec<ImageChip>) {
        self.push_user_at_with_steer(
            text,
            images,
            Some(chrono::Utc::now().timestamp_millis()),
            true,
        );
    }

    /// 【会话】【写入消息】接收正文、附件和可选原始时间 sent_at_ms，无返回值。
    pub fn push_user_at(&mut self, text: String, images: Vec<ImageChip>, sent_at_ms: Option<i64>) {
        self.push_user_at_with_steer(text, images, sent_at_ms, false);
    }

    /// 【会话】【写入消息】按是否并发插话写入用户消息，供回合折叠识别跨插话分段。
    fn push_user_at_with_steer(
        &mut self,
        text: String,
        images: Vec<ImageChip>,
        sent_at_ms: Option<i64>,
        steer: bool,
    ) {
        // 1. 补全占位消息时沿用原编号与已有时间
        if let Some(last) = self.entries.last_mut()
            && matches!(last.kind, EntryKind::User { .. })
            && self.turn_started.is_none()
            && last.text.is_empty()
        {
            last.text = text;
            last.kind = EntryKind::User { images, steer };
            if let Some(at) = sent_at_ms {
                self.user_times.entry(last.id).or_insert(at);
            }
            return;
        }
        // 2. 新建消息，仅登记来源明确的发送时间
        let id = self.alloc_id();
        if let Some(at) = sent_at_ms {
            self.user_times.insert(id, at);
        }
        self.entries.push(Entry {
            id,
            text,
            kind: EntryKind::User { images, steer },
        });
    }

    /// 【会话】【分段消息】追加未提供时间的文本 chunk 和图片 images，无返回值。
    pub fn append_user_chunk(&mut self, chunk: &str, images: Vec<ToolImage>) {
        self.append_user_chunk_at(chunk, images, None);
    }

    /// 【会话】【分段消息】接收文本、图片与原始时间，合并同一条消息时保留首个时间，无返回值。
    pub fn append_user_chunk_at(
        &mut self,
        chunk: &str,
        new_images: Vec<ToolImage>,
        sent_at_ms: Option<i64>,
    ) {
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::User { images, .. } = &mut last.kind
        {
            last.text.push_str(chunk);
            format::merge_user_chunk_images(&last.text, images, new_images);
            if let Some(at) = sent_at_ms {
                self.user_times.entry(last.id).or_insert(at);
            }
            return;
        }
        let mut images = Vec::new();
        format::merge_user_chunk_images(chunk, &mut images, new_images);
        self.push_user_at(chunk.to_owned(), images, sent_at_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【会话】【消息时间】无参数，验证实时、历史、分段和清空场景，无返回值。
    #[test]
    fn user_time_survives_chunks_and_never_uses_replay_time() {
        let mut t = Transcript::default();
        t.append_user_chunk("old", vec![]);
        assert_eq!(t.user_time_label(t.entries[0].id), None);
        t.append_assistant("reply");
        t.append_user_chunk_at("a", vec![], Some(1700000000000));
        t.append_user_chunk_at("b", vec![], Some(1700000001000));
        let id = t.entries.last().unwrap().id;
        assert_eq!(t.user_sent_at(id), Some(1700000000000));
        assert_eq!(t.user_time_label(id).unwrap().len(), 5);
        t.clear();
        assert_eq!(t.user_sent_at(id), None);
        t.push_user("new".into(), vec![]);
        assert!(t.user_sent_at(t.entries[0].id).is_some());
    }
}
