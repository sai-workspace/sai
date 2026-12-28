//! 【会话存储】【列表摘要】扫描时只保留当前记录及候选标题，不建立会话树和分支索引。

use super::{SessionSummary, journal};
use anyhow::Result;
use std::io::BufRead;

/// 【会话存储】【提取摘要】从 reader 逐行提取 updated_at 对应的列表项，草稿返回空值，损坏时返回错误。
pub(super) fn read(reader: impl BufRead, updated_at: String) -> Result<Option<SessionSummary>> {
    let mut substantive = false;
    let mut title = None;
    let mut priority = 0;
    let (header, _) = journal::scan(reader, |entry| {
        // 1. 【会话存储】【筛选草稿】找到首条有效内容后不再拼接后续消息文本
        substantive = substantive || entry.is_substantive();
        // 2. 【会话存储】【更新标题】同级显式标题取最新一条，推导标题只取首条用户消息
        if let Some((rank, candidate)) = entry.title_candidate() {
            if rank >= priority {
                priority = rank;
                title = Some(candidate.to_owned());
            }
        } else if title.is_none() {
            title = entry.fallback_title();
        }
    })?;
    Ok(substantive.then(|| SessionSummary {
        title: title.unwrap_or_default(),
        session_id: header.id,
        cwd: header.cwd,
        updated_at,
        backend: "builtin".to_owned(),
        parent_session_id: header.parent_session,
    }))
}
