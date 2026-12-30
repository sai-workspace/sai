//! 【共享配置】【兼容迁移】按字段拆分旧配置，仅更新发生变化的设置，保留手工添加的字段。

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::ModelsFile;

pub(super) type Object = Map<String, Value>;

const AGENT_KEYS: &[&str] = &[
    "instructionFile",
    "instruction_file",
    "basePrompt",
    "base_prompt",
    "jev",
    "tools",
    "shell",
    "subagent",
    "skills",
    "title",
    "prediction",
    "memory",
    "web",
];

/// 分别保存三个文件的原始 JSON 对象，迁移时不经过类型默认值或规范化。
#[derive(Clone, Default)]
pub(super) struct Sections {
    pub models: Object,
    pub agent: Object,
    pub acp: Object,
}

impl Sections {
    /// 【共享配置】【拆分旧字段】从当前模型文档提取旧字段，返回是否需要迁移。
    pub fn split(&mut self) -> Result<bool> {
        let mut legacy = false;
        for key in ["instructionFile", "basePrompt"] {
            if self.models.contains_key(key)
                && alias(key).is_some_and(|old| self.models.contains_key(old))
            {
                bail!("旧配置中字段 {key} 与别名重复");
            }
        }
        for &key in AGENT_KEYS {
            if let Some(value) = self.models.remove(key) {
                legacy = true;
                if !contains_key(&self.agent, key) {
                    self.agent.insert(key.into(), value);
                }
            }
        }
        if let Some(acp) = self.models.remove("acp") {
            legacy = true;
            match acp {
                Value::Null => {}
                Value::Object(fields) => {
                    for (key, value) in fields {
                        if !contains_key(&self.acp, &key) {
                            self.acp.insert(key, value);
                        }
                    }
                }
                _ => bail!("acp 必须是 JSON 对象"),
            }
        }
        Ok(legacy)
    }

    /// 【共享配置】【读取行为设置】仅返回属于 Agent 的字段，禁止跨文件覆盖供应商和后端。
    pub fn agent_fields(&self) -> Object {
        self.agent
            .iter()
            .filter(|(k, _)| AGENT_KEYS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// 【共享配置】【计算变更】将内存快照 config 分组，返回用于比较的标准字段。
    pub fn from_config(config: &ModelsFile) -> Result<Self> {
        let Value::Object(models) = serde_json::to_value(config)? else {
            bail!("配置快照必须是 JSON 对象");
        };
        let mut sections = Self {
            models,
            ..Self::default()
        };
        sections.split()?;
        Ok(sections)
    }

    /// 【共享配置】【增量更新】将 before 到 after 的差异应用到原始文档，保留未编辑内容。
    pub fn apply(&mut self, before: &Self, after: &Self) {
        patch(&mut self.models, &before.models, &after.models, true);
        // 【共享配置】【规范字段】行为设置的每个配置段独立保存，避免同时留下旧别名和新字段
        self.agent
            .retain(|key, _| before.agent.get(key) == after.agent.get(key));
        patch(&mut self.agent, &before.agent, &after.agent, true);
        patch(&mut self.acp, &before.acp, &after.acp, true);
    }
}

/// 【共享配置】【兼容别名】判断 fields 是否已有 key 或同义字段，返回独立文件的覆盖状态。
fn contains_key(fields: &Object, key: &str) -> bool {
    fields.contains_key(key) || alias(key).is_some_and(|other| fields.contains_key(other))
}

/// 【共享配置】【兼容别名】根据根字段 key 返回另一种拼写，无别名时返回空。
fn alias(key: &str) -> Option<&'static str> {
    for (camel, snake) in [
        ("instructionFile", "instruction_file"),
        ("basePrompt", "base_prompt"),
        ("cacheRetention", "cache_retention"),
        ("defaultBackend", "default_backend"),
        ("entryCommand", "entry_command"),
        ("launchCommand", "launch_command"),
    ] {
        if key == camel {
            return Some(snake);
        }
        if key == snake {
            return Some(camel);
        }
    }
    None
}

/// 【共享配置】【合并变更】比较前后快照并修改 raw，只有文件根层处理历史别名。
fn patch(raw: &mut Object, before: &Object, after: &Object, root: bool) {
    // 1. 【共享配置】【恢复默认值】仅移除明确清空的已知字段
    for key in before.keys().filter(|k| !after.contains_key(*k)) {
        raw.remove(key);
        if root && let Some(old) = alias(key) {
            raw.remove(old);
        }
    }
    // 2. 【共享配置】【保留扩展字段】递归更新供应商等映射，避免丢失未修改的手工配置
    for (key, value) in after {
        if before.get(key) == Some(value) {
            continue;
        }
        if root && let Some(old) = alias(key) {
            raw.remove(old);
        }
        if let (Some(Value::Object(target)), Some(Value::Object(prev)), Value::Object(next)) =
            (raw.get_mut(key), before.get(key), value)
        {
            patch(target, prev, next, false);
        } else {
            raw.insert(key.clone(), value.clone());
        }
    }
}
