//! 【个人助手】【事项存储】同一 Bot 的网页与工具共用一份版本化清单，工作进度与长期记忆分开。

use super::{
    BotPermissionMode, BotStore, SecretsBroker,
    bot_store::{check_path, lock_file, write_atomic},
};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Todo,
    InProgress,
    NeedsYou,
    Waiting,
    Done,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Comment {
    pub owner: bool,
    pub text: String,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub version: u64,
    pub title: String,
    pub description: String,
    pub done_means: String,
    pub status: Status,
    pub note: String,
    pub comments: Vec<Comment>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    Add {
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        done_means: String,
    },
    Update {
        id: u64,
        version: u64,
        title: Option<String>,
        description: Option<String>,
        done_means: Option<String>,
        status: Option<Status>,
        note: Option<String>,
        comment: Option<String>,
    },
}

/// 【个人助手】【事项定位】接收仓储和 Bot 编号，返回其专属普通文件路径。
pub(crate) fn path(store: &BotStore, bot: &str) -> Result<PathBuf> {
    let home = store.bot_dir(bot)?;
    check_path(store.root(), true)?;
    check_path(&home, true)?;
    let path = home.join("items.json");
    check_path(&path, false)?;
    Ok(path)
}

/// 【个人助手】【读取事项】接收仓储和 Bot 标识，返回全部事项，首次访问为空。
pub fn list(store: &BotStore, bot: &str) -> Result<Vec<Item>> {
    let path = path(store, bot)?;
    match fs::read(path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

/// 【个人助手】【校验内容】接收用户输入、长度限制和凭据库，返回可保存文本。
fn clean(input: String, limit: usize, secrets: &SecretsBroker) -> Result<String> {
    let value = input.trim();
    ensure!(
        value.chars().count() <= limit && !value.contains('\0'),
        "内容超过 {limit} 字符或包含无效字符"
    );
    ensure!(
        secrets.redact_output(value) == value,
        "事项不能包含密钥或凭据"
    );
    Ok(value.to_string())
}

/// 【个人助手】【写入事项】接收仓储、Bot 标识、操作、调用方权限和密钥库，网页主人操作不传模型权限，返回新版本。
pub fn save(
    store: &BotStore,
    bot: &str,
    edit: Edit,
    mode: Option<BotPermissionMode>,
    secrets: &SecretsBroker,
) -> Result<Item> {
    let path = path(store, bot)?;
    ensure!(path.parent().is_some_and(|p| p.is_dir()), "机器人不存在");
    let _lock = lock_file(&path.with_extension("lock"))?;
    let profile = store
        .load_bot(bot)?
        .ok_or_else(|| anyhow::anyhow!("机器人不存在"))?;
    if let Some(mode) = mode {
        ensure!(
            profile.config.enabled
                && profile.config.permission_mode == mode
                && mode != BotPermissionMode::ReadOnly,
            "机器人已停用或权限已变更"
        );
    }
    // 1. 锁内重读最新版本，过期页面无法覆盖新评论
    let mut items = list(store, bot)?;
    let now = Utc::now();
    let mut note_changed = false;
    let row = match edit {
        Edit::Add {
            title,
            description,
            done_means,
        } => {
            let id = items.last().map_or(1, |i| i.id + 1);
            items.push(Item {
                id,
                version: 1,
                title,
                description,
                done_means,
                status: Status::Todo,
                note: String::new(),
                comments: vec![],
                updated_at: now,
            });
            items.last_mut().unwrap()
        }
        Edit::Update {
            id,
            version,
            title,
            description,
            done_means,
            status,
            note,
            comment,
        } => {
            let row = items
                .iter_mut()
                .find(|i| i.id == id)
                .ok_or_else(|| anyhow::anyhow!("事项不存在"))?;
            ensure!(row.version == version, "事项已更新，请重新打开后再提交");
            if let Some(title) = title {
                row.title = title;
            }
            if let Some(description) = description {
                row.description = description;
            }
            if let Some(done_means) = done_means {
                row.done_means = done_means;
            }
            if let Some(status) = status
                && status != row.status
            {
                row.status = status;
                row.note.clear();
            }
            if let Some(note) = note {
                note_changed = note.trim() != row.note;
                row.note = note;
            }
            if let Some(text) = comment {
                let text = clean(text, 4000, secrets)?;
                ensure!(!text.is_empty(), "评论不能为空");
                row.comments.push(Comment {
                    owner: mode.is_none(),
                    text,
                    at: now,
                });
                if mode.is_none() && status.is_none() && row.status == Status::NeedsYou {
                    row.status = Status::InProgress;
                    row.note.clear();
                }
            }
            row.version += 1;
            row.updated_at = now;
            row
        }
    };
    // 2. 校验待决问题和等待原因，保留双方对话记录
    row.title = clean(std::mem::take(&mut row.title), 120, secrets)?;
    ensure!(
        !row.title.is_empty() && !row.title.contains(['\n', '\r']),
        "请填写单行标题"
    );
    row.description = clean(std::mem::take(&mut row.description), 4000, secrets)?;
    row.done_means = clean(std::mem::take(&mut row.done_means), 500, secrets)?;
    row.note = clean(std::mem::take(&mut row.note), 500, secrets)?;
    ensure!(
        !matches!(row.status, Status::NeedsYou | Status::Waiting) || !row.note.is_empty(),
        "请填写需要决定的问题或等待原因"
    );
    if note_changed
        && !row.note.is_empty()
        && matches!(row.status, Status::NeedsYou | Status::Waiting)
        && row.comments.last().is_none_or(|c| c.text != row.note)
    {
        row.comments.push(Comment {
            owner: mode.is_none(),
            text: row.note.clone(),
            at: now,
        });
    }
    let saved = row.clone();
    write_atomic(&path, &serde_json::to_string(&items)?)?;
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{
        personal::BotConfig, tests_e2e_helpers::temp_workspace, tools::bot_items::BotItems,
    };
    use serde_json::json;

    /// 【个人助手】【事项回归】无参数，验证跨端版本冲突、问题回复、撤销关闭和 Bot 隔离。
    #[test]
    fn web_and_bot_share_versioned_progress() {
        let root = temp_workspace("items");
        let store = BotStore::new(root.join("bots"));
        let secrets = SecretsBroker::new(root.join("vault.json"));
        for id in ["first", "second"] {
            let cfg = BotConfig::new_workspace(id, id, "").unwrap();
            store.create_bot(cfg, "", "").unwrap();
        }
        let tool = BotItems {
            store: store.clone(),
            id: "first".into(),
            mode: BotPermissionMode::AcceptEdits,
            secrets: secrets.clone(),
        };
        let web = |input| {
            save(
                &store,
                "first",
                serde_json::from_value(input).unwrap(),
                None,
                &secrets,
            )
        };
        let added = web(json!({"action":"add","title":"验收","done_means":"发布预览"})).unwrap();
        assert_eq!(added.status, Status::Todo);
        assert!(
            tool.run(json!({"action":"update","status":"waiting","id":1,"version":1}))
                .is_err()
        );
        tool.run(
            json!({"action":"update","id":1,"version":1,"status":"needs_you","note":"周五交付？"}),
        )
        .unwrap();
        assert!(web(json!({"action":"update","id":1,"version":1,"status":"done"})).is_err());
        let row = web(json!({"action":"update","id":1,"version":2,"comment":"可以"})).unwrap();
        assert_eq!(row.status, Status::InProgress);
        assert_eq!(row.comments.len(), 2);
        assert!(!row.comments[0].owner && row.comments[1].owner);
        assert!(
            tool.run(json!({"action":"show","id":1}))
                .unwrap()
                .contains("可以")
        );
        tool.run(json!({"action":"update","status":"done","id":1,"version":3}))
            .unwrap();
        assert_eq!(tool.run(json!({"action":"list"})).unwrap(), "[]");
        assert!(
            tool.run(json!({"action":"list","all":true}))
                .unwrap()
                .contains("验收")
        );
        web(json!({"action":"update","id":1,"version":4,"status":"todo"})).unwrap();
        assert!(list(&store, "second").unwrap().is_empty());
        assert!(list(&store, "../first").is_err());
        assert!(
            tool.run(json!({"action":"add","title":"sk-proj-12345678901234567890"}))
                .is_err()
        );
        assert!(
            tool.run(json!({"action":"add","title":"其他","bot_id":"second"}))
                .is_err()
        );
        let mut changed = store.load_bot("first").unwrap().unwrap().config;
        changed.permission_mode = BotPermissionMode::ReadOnly;
        store.save_config(&mut changed).unwrap();
        assert!(tool.run(json!({"action":"add","title":"已过期"})).is_err());
        assert_eq!(list(&store, "first").unwrap()[0].version, 5);
        fs::remove_dir_all(root).unwrap();
    }
}
