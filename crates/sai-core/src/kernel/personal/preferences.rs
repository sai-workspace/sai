//! 【个人助手】【档案设置】所有者编辑专属笔记、归档和投递偏好。

use super::{
    BotConfig, BotStore, SecretsBroker,
    bot_store::{check_path, lock_profile},
    items::{Item, Status},
    self_notes::{Change, Section, skills},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotPreferences {
    pub inactive_days: u16,
    pub wechat_enabled: bool,
    pub sharing_paused: bool,
    pub notifications: BotNotifications,
}

impl Default for BotPreferences {
    /// 【个人助手】【旧版迁移】无参数，保留微信、提问名单和通知行为，默认五天标为长期无活动。
    fn default() -> Self {
        Self {
            inactive_days: 5,
            wechat_enabled: true,
            sharing_paused: false,
            notifications: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotNotifications {
    pub muted: bool,
    pub decisions: bool,
    pub completed: bool,
    pub errors: bool,
}

impl Default for BotNotifications {
    /// 【个人助手】【通知默认值】无参数，返回现有的全量推送行为。
    fn default() -> Self {
        Self {
            muted: false,
            decisions: true,
            completed: true,
            errors: true,
        }
    }
}

impl BotPreferences {
    /// 【个人助手】【事项提醒】按当前时间检查 item 是否长期无活动，已结束和关闭提醒时返回否。
    pub fn inactive(&self, item: &Item) -> bool {
        self.inactive_days > 0
            && !matches!(item.status, Status::Done | Status::Cancelled)
            && (chrono::Utc::now() - item.updated_at).num_days() >= i64::from(self.inactive_days)
    }
}

/// 【个人助手】【档案编辑】使用固定目标，不接受任意路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note<'a> {
    Soul,
    Memory,
    Skill(&'a str),
}

impl<'a> Note<'a> {
    /// 【个人助手】【目标映射】返回笔记类型和可选技能名，无其他参数。
    fn parts(self) -> (Section, Option<&'a str>) {
        match self {
            Self::Soul => (Section::Soul, None),
            Self::Memory => (Section::Memory, None),
            Self::Skill(name) => (Section::Skill, Some(name)),
        }
    }
}

impl BotStore {
    /// 【个人助手】【技能目录】传入 id，返回运行时实际加载的专属技能文件名。
    pub fn skill_names(&self, id: &str) -> Result<Vec<String>> {
        let home = self.bot_dir(id)?;
        check_path(&home, true)?;
        Ok(skills(&home)
            .iter()
            .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
            .collect())
    }

    /// 【个人助手】【编辑原文】读取 id 的 note，拒绝把含密钥的正文载入编辑器，不存在返回空选项。
    pub fn owner_note(
        &self,
        id: &str,
        note: Note<'_>,
        secrets: &SecretsBroker,
    ) -> Result<Option<String>> {
        let home = self.bot_dir(id)?;
        check_path(&home, true)?;
        let (section, name) = note.parts();
        let file = section.path(&home, name)?;
        if !file.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(file)?;
        ensure!(
            secrets.redact_output(&text) == text,
            "内容可能含有凭据，请在本机文件中处理"
        );
        Ok(Some(text))
    }

    /// 【个人助手】【保存笔记】传入 id、目标 note、原文 expected、新正文 next 和密钥库，返回保存结果。
    pub fn save_owner_note(
        &self,
        id: &str,
        note: Note<'_>,
        expected: Option<String>,
        next: String,
        secrets: &SecretsBroker,
    ) -> Result<String> {
        let home = self.bot_dir(id)?;
        check_path(&home, true)?;
        let _lock = lock_profile(&home, ".self.lock")?;
        ensure!(self.load_bot(id)?.is_some(), "Bot 已移除");
        let (section, name) = note.parts();
        if name.is_some() {
            ensure!(!next.trim().is_empty(), "技能内容不能为空");
            section.path(&home, name)?;
            fs::create_dir_all(home.join("skills"))?;
        }
        section.edit(
            self,
            id,
            name,
            Change::OwnerEdit { expected, next },
            secrets,
        )
    }

    /// 【个人助手】【归档】核对已有档案 expected 后移动停用的 Bot，返回可恢复目录，不删除会话。
    pub fn archive_bot(&self, expected: &BotConfig) -> Result<PathBuf> {
        let home = self.bot_dir(&expected.id)?;
        check_path(&home, true)?;
        let _own = lock_profile(&home, ".self.lock")?;
        let _cfg = lock_profile(&home, ".config.lock")?;
        let current = self
            .load_bot(&expected.id)?
            .ok_or_else(|| anyhow::anyhow!("Bot 已移除"))?;
        ensure!(
            !current.config.enabled && current.config == *expected,
            "请先停用并刷新 Bot"
        );
        let archive = self.root().join(".archive");
        check_path(&archive, true)?;
        fs::create_dir_all(&archive)?;
        let dest = archive.join(format!(
            "{}-{}",
            expected.id,
            chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ")
        ));
        ensure!(!dest.exists(), "归档位置已存在");
        fs::rename(home, &dest)?;
        Ok(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::tests_e2e_helpers::temp_workspace;

    /// 【个人助手】【档案回归】无参数，覆盖兼容旧配置、授权收回、原文冲突、目录边界和归档，无返回值。
    #[test]
    fn owner_changes_are_scoped_and_recoverable() {
        let root = temp_workspace("owner-settings");
        let store = BotStore::new(root.join("bots"));
        let vault = SecretsBroker::new(root.join("vault"));
        let mut raw =
            serde_json::to_value(BotConfig::new_safe("daily", "每日", "").unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("preferences");
        let mut cfg: BotConfig = serde_json::from_value(raw).unwrap();
        assert!(cfg.preferences.wechat_enabled && cfg.preferences.notifications.completed);
        cfg.who_can_ask.push("guest".into());
        assert!(cfg.allows_requester("guest", false));
        cfg.preferences.sharing_paused = true;
        assert!(!cfg.allows_requester("guest", false));
        assert!(cfg.allows_requester("owner", true));
        store.create_bot(cfg.clone(), "原文", "历史").unwrap();
        store
            .save_owner_note(
                "daily",
                Note::Memory,
                Some("历史".into()),
                "新记录".into(),
                &vault,
            )
            .unwrap();
        assert!(
            store
                .save_owner_note(
                    "daily",
                    Note::Memory,
                    Some("历史".into()),
                    "旧草稿".into(),
                    &vault
                )
                .is_err()
        );
        assert_eq!(store.list_memory_backups("daily").unwrap().len(), 1);
        assert!(
            store
                .save_owner_note("daily", Note::Skill("../x"), None, "测试".into(), &vault)
                .is_err()
        );
        store
            .save_owner_note("daily", Note::Skill("review"), None, "审查".into(), &vault)
            .unwrap();
        assert_eq!(store.skill_names("daily").unwrap(), vec!["review.md"]);
        assert!(store.archive_bot(&cfg).is_err());
        cfg.enabled = false;
        store.save_config(&mut cfg).unwrap();
        // 1. 【个人助手】【归档竞争】编辑期间不能移动目录，释放锁后可立即重试
        let home = store.bot_dir(&cfg.id).unwrap();
        let editing = lock_profile(&home, ".self.lock").unwrap();
        assert!(store.archive_bot(&cfg).is_err());
        drop(editing);
        let archived = store.archive_bot(&cfg).unwrap();
        assert!(store.list_bots().unwrap().is_empty());
        assert!(store.save_config(&mut cfg).is_err());
        assert_eq!(
            fs::read_to_string(archived.join("MEMORY.md")).unwrap(),
            "新记录"
        );
        let _ = fs::remove_dir_all(root);
    }
}
