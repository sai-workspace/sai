//! 【内置内核】【按需技能加载工具】迁移自 Codex `ext/skills`，提供 `skills_list` 与
//! `skills_read` 两个延迟工具，支持按需列出本地 `SKILL.md` 清单并按名称读取全文，
//! 同时通过运行时桥接标记会话已加载技能集以防 Jev 重复预选。

use serde_json::{Value, json};

use crate::completion::discover_kernel_skills;

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::skill_policy::SkillPolicyConfig;
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

const MAX_SKILL_DOC_CHARS: usize = 32_000;

/// 列出当前工作区与用户目录下已发现的全部 `SKILL.md` 技能摘要。
pub struct SkillsListTool;

impl KernelTool for SkillsListTool {
    fn name(&self) -> &'static str {
        "skills_list"
    }

    fn description(&self) -> &'static str {
        "List built-in sai skills (`sai_builtin_skills`) separately from external workspace/user SKILL.md workflows (`external_skills`)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "skills",
            keywords: &[
                "skill",
                "skills",
                "workflow",
                "instructions",
                "技能",
                "技能列表",
            ],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let cwd = ctx.cwd.to_string_lossy();
            let (policy, jev_enabled) = match &ctx.runtime_bridge {
                Some(bridge) => bridge.skill_policy_state().await,
                None => (SkillPolicyConfig::default(), false),
            };
            let skills = discover_kernel_skills(&cwd);
            let mut sai_builtin = Vec::new();
            let mut external = Vec::new();
            for s in skills {
                let exposure = policy.resolve_for_entry(&s, jev_enabled);
                if exposure.is_hidden() {
                    continue;
                }
                let item = json!({
                    "name": s.name,
                    "source": s.source_tag(),
                    "exposure": exposure.as_str(),
                    "description": s.description,
                    "location": s.location_display(),
                });
                if s.is_sai_builtin() {
                    sai_builtin.push(item);
                } else {
                    external.push(item);
                }
            }
            if sai_builtin.is_empty() && external.is_empty() {
                return ToolOutput::ok_text("当前未发现任何可用技能（或均已被策略隐藏）。");
            }
            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({
                    "sai_builtin_skills": sai_builtin,
                    "external_skills": external,
                }))
                .unwrap_or_default(),
            )
        })
    }
}

/// 按精确名称读取指定 `SKILL.md` 全文并登记为当前会话已加载技能。
pub struct SkillsReadTool;

impl KernelTool for SkillsReadTool {
    fn name(&self) -> &'static str {
        "skills_read"
    }

    fn description(&self) -> &'static str {
        "Read the full SKILL.md instructions for a named skill discovered via `skills_list`, `tool_search`, or Jev preselection."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exact skill name to read"
                }
            },
            "required": ["name"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "skills",
            keywords: &["skill", "read", "load", "SKILL.md", "读取技能", "加载技能"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("skills_read")
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(name) = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("skills_read 参数缺失: name 不能为空");
            };
            let cwd = ctx.cwd.to_string_lossy();
            let (policy, jev_enabled) = match &ctx.runtime_bridge {
                Some(bridge) => bridge.skill_policy_state().await,
                None => (SkillPolicyConfig::default(), false),
            };
            let skills = discover_kernel_skills(&cwd);
            let Some(entry) = skills
                .into_iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
            else {
                return ToolOutput::err_text(format!(
                    "未找到名为 `{name}` 的技能，可先调用 `skills_list` 或 `tool_search` 查看可用名称"
                ));
            };
            let exposure = policy.resolve_for_entry(&entry, jev_enabled);
            if exposure.is_hidden() {
                return ToolOutput::err_text(format!(
                    "技能 `{}` 已被当前 `skills` 策略配置为隐藏禁用（hidden）",
                    entry.name
                ));
            }
            let content = if let Some(raw) = entry.inline_content {
                clip_skill_doc(raw)
            } else {
                match tokio::fs::read_to_string(&entry.path).await {
                    Ok(raw) => clip_skill_doc(&raw),
                    Err(e) => {
                        return ToolOutput::err_text(format!(
                            "读取技能 `{}` 文档失败: {e}",
                            entry.name
                        ));
                    }
                }
            };
            if let Some(bridge) = &ctx.runtime_bridge {
                bridge.mark_skill_loaded(entry.name.clone()).await;
            }
            ToolOutput::ok_text(format!(
                "# Skill: {}\nSource: {}\nExposure: {}\nLocation: {}\n\n{content}",
                entry.name,
                entry.source_tag(),
                exposure.as_str(),
                entry.location_display()
            ))
        })
    }
}

/// 供 `request_capability` 等模块按策略安全读取截断后的技能全文（自动拦截 `Hidden` 技能）。
///
/// 参数:
/// - `cwd`: 当前工作区目录
/// - `name`: 技能名称（大小写不敏感）
/// - `policy`: 当前生效的 `SkillPolicyConfig`
/// - `jev_routing_enabled`: 当前会话是否开启 Jev 路由
///
/// 返回:
/// - 命中且未被隐藏时返回 `Some((来源标签, 规范名称, 位置字符串, 截断后正文))`
pub fn read_skill_document_with_policy(
    cwd: &str,
    name: &str,
    policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
) -> Option<(&'static str, String, String, String)> {
    let entry = discover_kernel_skills(cwd)
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))?;
    if policy
        .resolve_for_entry(&entry, jev_routing_enabled)
        .is_hidden()
    {
        return None;
    }
    let raw = entry.read_content().ok()?;
    Some((
        entry.source_tag(),
        entry.name.clone(),
        entry.location_display(),
        clip_skill_doc(&raw),
    ))
}

fn clip_skill_doc(raw: &str) -> String {
    if raw.chars().count() <= MAX_SKILL_DOC_CHARS {
        return raw.to_string();
    }
    let head: String = raw.chars().take(MAX_SKILL_DOC_CHARS).collect();
    format!("{head}\n\n...(truncated at {MAX_SKILL_DOC_CHARS} chars)")
}
