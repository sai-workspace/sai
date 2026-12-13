//! 【个人助手】【自我管理】只接受当前 Bot 可以自行维护的字段，禁止修改授权、后端和路由标识。

use super::bot_store::{check_path, lock_profile};
use super::self_notes::{Change, Section, skills};
use super::{BotConfig, BotExecutionGuard, BotPermissionMode, BotStore, SecretsBroker};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Show {},
    Profile {
        name: Option<String>,
        description: Option<String>,
    },
    Read {
        section: Section,
        skill: Option<String>,
    },
    Append {
        section: Section,
        skill: Option<String>,
        text: String,
    },
    Replace {
        section: Section,
        skill: Option<String>,
        old: String,
        text: String,
    },
    Forget {
        old: String,
    },
    Undo {
        section: Section,
        skill: Option<String>,
    },
    LookAround {
        enabled: Option<bool>,
        interval_hours: Option<u8>,
        weekdays_only: Option<bool>,
    },
    MemoryUpkeep {
        enabled: Option<bool>,
        hour_utc: Option<u8>,
        catch_up_on_wake: Option<bool>,
    },
}

/// 【个人助手】【字段校验】接收单行档案文本和字符上限，拒绝空白、控制符和标签。
fn validate_line(value: &str, limit: usize) -> Result<()> {
    ensure!(
        !value.trim().is_empty()
            && value.chars().count() <= limit
            && !value.contains(['<', '>'])
            && !value.chars().any(char::is_control),
        "名称和职责必须为非空单行文本，不能含标签，最多 {limit} 字符"
    );
    Ok(())
}

impl Action {
    /// 【个人助手】【解析操作】接收工具参数和密钥库，返回通过字段与敏感信息校验的动作。
    pub(crate) fn parse(args: &Value, secrets: &SecretsBroker) -> Result<Self> {
        let input: Self = serde_json::from_value(args.clone()).map_err(|_| {
            anyhow::anyhow!(
                "操作或参数不合法，只能修改自己的名称、职责、人设、记忆、技能和定时设置"
            )
        })?;
        for value in args
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(Value::as_str)
        {
            ensure!(
                !value.contains('\0') && value.chars().count() <= 12000,
                "参数含空字符或过长"
            );
            ensure!(secrets.redact_output(value) == value, "不能保存密钥或凭据");
        }
        match &input {
            Self::Profile { name, description } => {
                ensure!(
                    name.is_some() || description.is_some(),
                    "需要提供名称或职责"
                );
                if let Some(name) = name {
                    validate_line(name, 64)?;
                    ensure!(!name.contains('"'), "名称不能包含双引号");
                }
                if let Some(desc) = description {
                    validate_line(desc, 512)?;
                }
            }
            Self::LookAround {
                enabled,
                interval_hours,
                weekdays_only,
            } => {
                ensure!(
                    enabled.is_some() || interval_hours.is_some() || weekdays_only.is_some(),
                    "请指定巡检设置"
                );
                ensure!(
                    interval_hours.is_none_or(|h| (1..=168).contains(&h)),
                    "巡检间隔应为 1 至 168 小时"
                );
            }
            Self::MemoryUpkeep {
                enabled,
                hour_utc,
                catch_up_on_wake,
            } => {
                ensure!(
                    enabled.is_some() || hour_utc.is_some() || catch_up_on_wake.is_some(),
                    "请指定整理设置"
                );
                ensure!(
                    hour_utc.is_none_or(|h| h < 24),
                    "记忆整理的 UTC 小时应为 0 至 23"
                );
            }
            _ => {}
        }
        Ok(input)
    }

    /// 【个人助手】【限定目标】传入仓储和当前 Bot 标识，返回动作唯一允许操作的文件。
    fn target(&self, store: &BotStore, id: &str) -> Result<PathBuf> {
        let dir = store.bot_dir(id)?;
        check_path(store.root(), true)?;
        check_path(&dir, true)?;
        check_path(&dir.join("bot.json"), false)?;
        match self {
            Self::Read { section, skill }
            | Self::Append { section, skill, .. }
            | Self::Replace { section, skill, .. }
            | Self::Undo { section, skill } => section.path(&dir, skill.as_deref()),
            Self::Forget { .. } => Section::Memory.path(&dir, None),
            _ => Ok(dir.join("bot.json")),
        }
    }

    /// 【个人助手】【处理请求】接收受信任的绑定、原权限和密钥库，返回简要结果或已脱敏的正文。
    pub(crate) fn run(
        self,
        store: &BotStore,
        id: &str,
        mode: BotPermissionMode,
        secrets: &SecretsBroker,
    ) -> Result<String> {
        // 1. 写操作互斥，重新检查磁盘权限，避免旧路由继续写入
        self.target(store, id)?;
        let home = store.bot_dir(id)?;
        let writing = !matches!(self, Self::Read { .. } | Self::Show {});
        let _lock = if writing {
            ensure!(
                mode != BotPermissionMode::ReadOnly,
                "只读模式下无法修改档案"
            );
            Some(lock_profile(&home, ".self.lock")?)
        } else {
            None
        };
        let mut cfg: BotConfig = serde_json::from_slice(&std::fs::read(home.join("bot.json"))?)?;
        ensure!(
            cfg.enabled && cfg.id == id && cfg.permission_mode == mode,
            "Bot 已停用或绑定与权限已变化"
        );
        let previous = cfg.clone();
        // 2. 笔记与档案分开处理，配置只保存明确指定的字段
        match self {
            Self::Show {} => return Ok(secrets.redact_output(&summary(&cfg, &home))),
            Self::Read { section, skill } => {
                return section.edit(store, id, skill.as_deref(), Change::Read, secrets);
            }
            Self::Append {
                section,
                skill,
                text,
            } => return section.edit(store, id, skill.as_deref(), Change::Append(text), secrets),
            Self::Replace {
                section,
                skill,
                old,
                text,
            } => {
                return section.edit(
                    store,
                    id,
                    skill.as_deref(),
                    Change::Replace { old, new: text },
                    secrets,
                );
            }
            Self::Forget { old } => {
                return Section::Memory.edit(store, id, None, Change::Forget(old), secrets);
            }
            Self::Undo { section, skill } => {
                return section.edit(store, id, skill.as_deref(), Change::Undo, secrets);
            }
            Self::Profile { name, description } => {
                if let Some(name) = name {
                    cfg.name = name.trim().to_owned();
                }
                if let Some(description) = description {
                    cfg.description = description.trim().to_owned();
                }
            }
            Self::LookAround {
                enabled,
                interval_hours,
                weekdays_only,
            } => {
                let look = &mut cfg.look_around;
                if let Some(value) = enabled {
                    if value && !look.enabled {
                        look.enabled_at = Some(chrono::Utc::now());
                    }
                    look.enabled = value;
                }
                if let Some(value) = interval_hours {
                    look.interval_hours = value;
                }
                if let Some(value) = weekdays_only {
                    look.weekdays_only = value;
                }
            }
            Self::MemoryUpkeep {
                enabled,
                hour_utc,
                catch_up_on_wake,
            } => {
                let upkeep = &mut cfg.memory_upkeep;
                if let Some(value) = enabled {
                    upkeep.enabled = value;
                }
                if let Some(value) = hour_utc {
                    upkeep.hour_utc = value;
                }
                if let Some(value) = catch_up_on_wake {
                    upkeep.catch_up_on_wake = value;
                }
            }
        }
        if cfg != previous {
            store.save_config(&mut cfg)?;
        }
        Ok(secrets.redact_output(&summary(&cfg, &home)))
    }
}

/// 【个人助手】【预检目标】接收当前守卫和输入，只允许所有者交互访问对应档案，返回审批快照路径。
pub(crate) fn checked_target(
    guard: &BotExecutionGuard,
    tool: &str,
    args: &Value,
) -> Result<PathBuf> {
    ensure!(
        guard.owner_request
            && !guard.unattended
            && guard.routine_id.is_none()
            && guard.run_profile == super::BotRunProfile::Interactive,
        "只有所有者直接对话可以管理 Bot 自身"
    );
    let store = guard
        .bot_store
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("当前会话未绑定档案"))?;
    if tool == "bot_items" {
        if !matches!(args["action"].as_str(), Some("list" | "show")) {
            serde_json::from_value::<super::items::Edit>(args.clone())?;
        }
        return super::items::path(store, &guard.bot_id);
    }
    Action::parse(args, &guard.secrets)?.target(store, &guard.bot_id)
}

/// 【个人助手】【档案摘要】传入配置和专属目录，返回可修改字段、只读权限与技能名。
fn summary(cfg: &BotConfig, home: &Path) -> String {
    let names: Vec<_> = skills(home)
        .iter()
        .filter_map(|p| p.file_stem()?.to_str().map(str::to_owned))
        .collect();
    json!({
        "name":cfg.name, "description":cfg.description, "permission_mode":cfg.permission_mode,
        "look_around":cfg.look_around, "memory_upkeep":cfg.memory_upkeep, "skills":names
    })
    .to_string()
}
