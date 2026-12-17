//! 【内置内核】【技能暴露面与分级配置策略】类比 `ToolPolicyConfig` / `ToolExposure`，
//! 为 `sai` 内置技能与外部工作区/用户技能提供 4 态暴露控制（`index` / `name_only` /
//! `jev_route` / `hidden`），最高暴露档仅暴露名称与描述索引（绝不将完整 `SKILL.md` 灌入静态前缀），
//! 支持按来源默认值、黑白名单、`force_*` 列表与单技能 `overrides` 精细配置，持久化于 `models.json` 的 `skills` 字段并支持热重载。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::completion::SkillEntry;

/// 单个技能的 4 态暴露面（控制静态系统提示词注入形态与是否交给 Jev 路由）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillExposure {
    /// 索引暴露（最高暴露档，未配置技能的默认态）：系统提示词暴露 `name + description + location`，按需用 `skills_read`/`read` 读取全文
    #[default]
    #[serde(alias = "direct", alias = "summary", alias = "metadata")]
    Index,
    /// 仅暴露名字：系统提示词仅暴露 `<name>`（极省 Token），可按名字读全文或交由 Jev 补推简介
    #[serde(alias = "name-only", alias = "name")]
    NameOnly,
    /// 交给 Jev / 延迟发现路由：不占静态前缀，由 Jev 预选或 `tool_search`/`skills_list` 按需发现
    #[serde(
        alias = "jev-route",
        alias = "jev",
        alias = "deferred",
        alias = "on_demand"
    )]
    JevRoute,
    /// 策略禁用/隐藏：不出现在系统提示词、Jev 路由、`tool_search`、`skills_list` 与 `skills_read` 中
    #[serde(alias = "disabled", alias = "deny", alias = "off")]
    Hidden,
}

impl SkillExposure {
    /// 解析用户命令行或配置中的技能暴露档位字符串（支持中英文与常见别名）。
    ///
    /// 参数:
    /// - `raw`: 原始档位字符串
    ///
    /// 返回:
    /// - 合法档位返回 `Some(SkillExposure)`，否则返回 `None`
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "index" | "direct" | "summary" | "metadata" | "索引" => Some(Self::Index),
            "name_only" | "name-only" | "name" | "仅名" | "仅名称" => Some(Self::NameOnly),
            "jev_route" | "jev-route" | "jev" | "deferred" | "on_demand" | "路由" => {
                Some(Self::JevRoute)
            }
            "hidden" | "disabled" | "deny" | "off" | "隐藏" | "禁用" => Some(Self::Hidden),
            _ => None,
        }
    }

    /// 按 4 态顺序循环切换至下一档暴露面（供交互界面快捷键快速切换）。
    pub const fn cycle_next(self) -> Self {
        match self {
            Self::Index => Self::NameOnly,
            Self::NameOnly => Self::JevRoute,
            Self::JevRoute => Self::Hidden,
            Self::Hidden => Self::Index,
        }
    }

    /// 返回适合界面徽标展示的紧凑中文标签。
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Index => "索引",
            Self::NameOnly => "仅名",
            Self::JevRoute => "Jev",
            Self::Hidden => "隐藏",
        }
    }

    /// 返回标准持久化字符串标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::NameOnly => "name_only",
            Self::JevRoute => "jev_route",
            Self::Hidden => "hidden",
        }
    }

    /// 是否需要写入静态系统提示词（`Index` / `NameOnly`）。
    pub const fn appears_in_prompt(self) -> bool {
        matches!(self, Self::Index | Self::NameOnly)
    }

    /// 是否应作为候选送入 Jev 语义路由（`JevRoute` 未曝光；`NameOnly` 仅暴露名字，命中后可补推简介）。
    pub const fn participates_in_jev_routing(self) -> bool {
        matches!(self, Self::JevRoute | Self::NameOnly)
    }

    /// 是否被策略完全隐藏禁用。
    pub const fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden)
    }
}

/// 技能暴露与路由配置（持久化于 `models.json` 的可选 `skills` 字段，结构对称于 `tools`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SkillPolicyConfig {
    /// `sai` 内置技能默认暴露面（留空时默认 `index`，即名称 + 描述）
    #[serde(
        default,
        alias = "builtin_default",
        skip_serializing_if = "Option::is_none"
    )]
    pub builtin_default: Option<SkillExposure>,
    /// 外部工作区/用户目录技能默认暴露面（留空时默认 `index`，即名称 + 描述）
    #[serde(
        default,
        alias = "external_default",
        skip_serializing_if = "Option::is_none"
    )]
    pub external_default: Option<SkillExposure>,
    /// 允许启用的技能白名单（为空表示允许全部已发现技能）
    #[serde(default, alias = "allow_skills", skip_serializing_if = "Vec::is_empty")]
    pub allow_skills: Vec<String>,
    /// 强制禁用的技能黑名单（最高优先级，命中后置为 `hidden`）
    #[serde(default, alias = "deny_skills", skip_serializing_if = "Vec::is_empty")]
    pub deny_skills: Vec<String>,
    /// 强制在系统提示词中暴露完整索引（名称 + 描述 + 路径）的技能名列表（`index`）
    #[serde(
        default,
        alias = "force_index",
        alias = "force_direct",
        alias = "index_skills",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub force_index: Vec<String>,
    /// 强制仅暴露名字的技能名列表（`name_only`）
    #[serde(
        default,
        alias = "force_name_only",
        alias = "name_only_skills",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub force_name_only: Vec<String>,
    /// 强制交给 Jev / 延迟发现路由的技能名列表（`jev_route`）
    #[serde(
        default,
        alias = "force_jev_route",
        alias = "jev_route_skills",
        alias = "force_deferred",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub force_jev_route: Vec<String>,
    /// 单技能细粒度覆盖映射表（`{ "<skill-name>": "index" | "name_only" | "jev_route" | "hidden" }`）
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, SkillExposure>,
}

/// 统计当前全部已发现技能在各暴露态下的分布数量（供 `/tools` 与 `reload_config` 展示）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkillExposureCounts {
    pub index: usize,
    pub name_only: usize,
    pub jev_route: usize,
    pub hidden: usize,
}

impl SkillPolicyConfig {
    /// 计算指定技能在当前策略与 Jev 路由开关下的最终 `SkillExposure`。
    ///
    /// 优先级（高 -> 低）：
    /// 1. `deny_skills` -> `Hidden`
    /// 2. 非空 `allow_skills` 未命中 -> `Hidden`
    /// 3. `overrides` 单技能显式覆写
    /// 4. `force_index` / `force_name_only` / `force_jev_route`
    /// 5. 按来源默认值 `builtin_default` / `external_default`
    /// 6. 全局默认回退：所有扫描发现但未显式配置的技能一律走 `Index`（名称 + 描述 + 路径）
    ///
    /// 参数:
    /// - `name`: 技能名称（大小写不敏感匹配）
    /// - `is_sai_builtin`: 是否为 `sai` 内置技能
    /// - `_jev_routing_enabled`: 保留参数用于调用方对齐策略上下文（未配置技能不再因开启 Jev 隐式降级）
    ///
    /// 返回:
    /// - 生效后的 `SkillExposure`
    pub fn resolve_exposure(
        &self,
        name: &str,
        is_sai_builtin: bool,
        _jev_routing_enabled: bool,
    ) -> SkillExposure {
        // 1. 黑白名单访问控制具有最高优先级
        if contains_ignore_case(&self.deny_skills, name) {
            return SkillExposure::Hidden;
        }
        if !self.allow_skills.is_empty() && !contains_ignore_case(&self.allow_skills, name) {
            return SkillExposure::Hidden;
        }

        // 2. 单技能 overrides 映射表覆写
        if let Some((_, exp)) = self
            .overrides
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            return *exp;
        }

        // 3. 分类 force_* 快捷列表覆写
        if contains_ignore_case(&self.force_index, name) {
            return SkillExposure::Index;
        }
        if contains_ignore_case(&self.force_name_only, name) {
            return SkillExposure::NameOnly;
        }
        if contains_ignore_case(&self.force_jev_route, name) {
            return SkillExposure::JevRoute;
        }

        // 4. 按内置/外部来源默认值解析
        if is_sai_builtin {
            if let Some(exp) = self.builtin_default {
                return exp;
            }
        } else if let Some(exp) = self.external_default {
            return exp;
        }

        // 5. 扫描发现但未显式配置的技能默认走 Index（名字和简介都暴露）
        SkillExposure::Index
    }

    /// 针对具体 `SkillEntry` 解析其最终 `SkillExposure`。
    pub fn resolve_for_entry(
        &self,
        entry: &SkillEntry,
        jev_routing_enabled: bool,
    ) -> SkillExposure {
        self.resolve_exposure(&entry.name, entry.is_sai_builtin(), jev_routing_enabled)
    }

    /// 统计一组技能在当前策略下各暴露态的数量分布。
    pub fn summarize_counts(
        &self,
        skills: &[SkillEntry],
        jev_routing_enabled: bool,
    ) -> SkillExposureCounts {
        let mut counts = SkillExposureCounts::default();
        for skill in skills {
            match self.resolve_for_entry(skill, jev_routing_enabled) {
                SkillExposure::Index => counts.index += 1,
                SkillExposure::NameOnly => counts.name_only += 1,
                SkillExposure::JevRoute => counts.jev_route += 1,
                SkillExposure::Hidden => counts.hidden += 1,
            }
        }
        counts
    }

    /// 判断指定技能是否存在显式配置覆盖（命中 `deny_skills`、`overrides` 或任一 `force_*` 列表）。
    ///
    /// 参数:
    /// - `name`: 技能名称（大小写不敏感）
    ///
    /// 返回:
    /// - 存在显式配置覆盖时返回 `true`
    pub fn has_explicit_override(&self, name: &str) -> bool {
        contains_ignore_case(&self.deny_skills, name)
            || self.overrides.keys().any(|k| k.eq_ignore_ascii_case(name))
            || contains_ignore_case(&self.force_index, name)
            || contains_ignore_case(&self.force_name_only, name)
            || contains_ignore_case(&self.force_jev_route, name)
    }

    /// 【内置内核】【设置单技能暴露档位】清理冲突列表项并写入 `overrides`，必要时同步维护非空白名单。
    ///
    /// 参数:
    /// - `name`: 技能名称
    /// - `exposure`: 目标暴露档位
    pub fn set_skill_override(&mut self, name: &str, exposure: SkillExposure) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        // 1. 清理历史大小写冲突条目，避免黑名单或 force_* 掩盖新的 overrides
        self.clear_skill_override(trimmed);
        // 2. 当配置了白名单且目标非隐藏时，确保该技能处于白名单内
        if !self.allow_skills.is_empty()
            && !exposure.is_hidden()
            && !contains_ignore_case(&self.allow_skills, trimmed)
        {
            self.allow_skills.push(trimmed.to_string());
        }
        self.overrides.insert(trimmed.to_string(), exposure);
    }

    /// 【内置内核】【清除单技能显式覆盖】移除该技能在 `overrides`、`deny_skills` 与 `force_*` 中的条目，恢复默认策略。
    ///
    /// 参数:
    /// - `name`: 技能名称
    ///
    /// 返回:
    /// - 若实际移除了至少一项显式配置返回 `true`
    pub fn clear_skill_override(&mut self, name: &str) -> bool {
        let trimmed = name.trim();
        let before = self.overrides.len()
            + self.deny_skills.len()
            + self.force_index.len()
            + self.force_name_only.len()
            + self.force_jev_route.len();
        self.overrides
            .retain(|k, _| !k.eq_ignore_ascii_case(trimmed));
        self.deny_skills
            .retain(|k| !k.eq_ignore_ascii_case(trimmed));
        self.force_index
            .retain(|k| !k.eq_ignore_ascii_case(trimmed));
        self.force_name_only
            .retain(|k| !k.eq_ignore_ascii_case(trimmed));
        self.force_jev_route
            .retain(|k| !k.eq_ignore_ascii_case(trimmed));
        let after = self.overrides.len()
            + self.deny_skills.len()
            + self.force_index.len()
            + self.force_name_only.len()
            + self.force_jev_route.len();
        before != after
    }

    /// 设置内置或外部技能来源的默认暴露档位（传 `None` 恢复系统缺省 `index`）。
    ///
    /// 参数:
    /// - `builtin`: `true` 修改内置技能默认档，`false` 修改外部技能默认档
    /// - `exposure`: 目标默认暴露档位或 `None`
    pub fn set_source_default(&mut self, builtin: bool, exposure: Option<SkillExposure>) {
        if builtin {
            self.builtin_default = exposure;
        } else {
            self.external_default = exposure;
        }
    }
}

fn contains_ignore_case(list: &[String], target: &str) -> bool {
    list.iter().any(|item| item.eq_ignore_ascii_case(target))
}
