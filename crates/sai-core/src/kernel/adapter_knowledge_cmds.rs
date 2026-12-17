//! 【内置内核】【Skills 与 Memory 斜杠管理命令】提供 `/skills` 与 `/memory` 的查看、检索、
//! 策略调整、持久化写盘与增删改查逻辑，同时向 TUI 带参直执命令与无头/微信内核会话共享统一格式化输出。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::Mutex as AsyncMutex;

use crate::completion::discover_kernel_skills;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::jev_bridge::persist_tool_visibility;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::config_store::{save_memory_distill_config, save_skill_policy};
use crate::kernel::session::memory_distill_config::MemoryDistillConfig;
use crate::kernel::tools::memory::{
    delete_scoped_memory, list_scoped_memory_summaries, read_scoped_memory,
    search_scoped_memories_bm25, write_scoped_memory,
};
use crate::kernel::tools::memory_scope::{
    MemoryScope, resolve_project_memory_dir, split_scoped_name,
};
use crate::kernel::tools::skill_policy::{SkillExposure, SkillPolicyConfig};

/// 【内置内核】【渲染 Skills 清单 Markdown】区分内置技能与外部技能，展示生效暴露档、显式覆写标记与加载状态。
///
/// 参数:
/// - `cwd`: 当前工作区目录
/// - `policy`: 当前生效的技能暴露策略
/// - `jev_routing_enabled`: 当前是否开启 Jev 语义路由
/// - `loaded_skills`: 本会话已读全文的技能集合（非内核上下文可传空集）
/// - `announced_skills`: 本会话已由 Jev 预告的技能集合（非内核上下文可传空集）
///
/// 返回:
/// - 格式化后的 Markdown 字符串
pub fn render_skills_summary_markdown(
    cwd: &str,
    policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
    loaded_skills: &BTreeSet<String>,
    announced_skills: &BTreeSet<String>,
) -> String {
    let skills = discover_kernel_skills(cwd);
    let counts = policy.summarize_counts(&skills, jev_routing_enabled);
    let builtin_def = policy
        .builtin_default
        .map_or("index(默认)", SkillExposure::as_str);
    let external_def = policy
        .external_default
        .map_or("index(默认)", SkillExposure::as_str);

    let mut out = format!(
        "**Skills 暴露与管理（共 {} 个）**\n\
         - 统计：索引 {} · 仅名 {} · Jev路由 {} · 隐藏 {}\n\
         - 来源默认：内置 `{builtin_def}` · 外部 `{external_def}`\n",
        skills.len(),
        counts.index,
        counts.name_only,
        counts.jev_route,
        counts.hidden,
    );

    if skills.is_empty() {
        out.push_str("\n（当前工作区与全局目录下未发现技能）\n");
    } else {
        out.push_str(
            "\n| 技能名 | 来源 | 暴露档 | 状态 | 简介 |\n| --- | --- | --- | --- | --- |\n",
        );
        for entry in &skills {
            let exp = policy.resolve_for_entry(entry, jev_routing_enabled);
            let override_mark = if policy.has_explicit_override(&entry.name) {
                "*"
            } else {
                ""
            };
            let runtime_state = if loaded_skills.contains(&entry.name) {
                "已读全文"
            } else if announced_skills.contains(&entry.name) {
                "已预告"
            } else {
                "-"
            };
            let desc = clip_table_cell(&entry.description, 44);
            out.push_str(&format!(
                "| `{}` | `{}` | `{}{}` | {} | {} |\n",
                entry.name,
                entry.source_tag(),
                exp.as_str(),
                override_mark,
                runtime_state,
                desc,
            ));
        }
    }

    out.push_str(
        "\n用法：`/skills`（交互面板）· `/skills show <名>` · `/skills set <名> <index|name_only|jev_route|hidden>` · `/skills reset <名>` · `/skills default <builtin|external> <档位|reset>` · `/skills reload`",
    );
    out
}

/// 【内置内核】【渲染单条 Skill 全文 Markdown】不拦截 `Hidden` 技能，便于用户审查已隐藏技能正文。
///
/// 参数:
/// - `cwd`: 当前工作区目录
/// - `name`: 技能名称（大小写不敏感）
/// - `policy`: 当前生效的技能策略
/// - `jev_routing_enabled`: 是否开启 Jev 路由
///
/// 返回:
/// - 命中时返回 `Ok(Markdown)`，未找到或读取失败返回 `Err(原因)`
pub fn render_skill_detail_markdown(
    cwd: &str,
    name: &str,
    policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
) -> Result<String, String> {
    let target = name.trim();
    if target.is_empty() {
        return Err("用法：`/skills show <技能名>`".into());
    }
    let Some(entry) = discover_kernel_skills(cwd)
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(target))
    else {
        return Err(format!("未找到名为 `{target}` 的技能"));
    };
    let exp = policy.resolve_for_entry(&entry, jev_routing_enabled);
    let content = entry
        .read_content()
        .map_err(|e| format!("读取技能 `{}` 失败: {e}", entry.name))?;
    Ok(format!(
        "### Skill: `{}`\n- 来源：`{}` · 暴露档：`{}` · 路径：`{}`\n\n{}",
        entry.name,
        entry.source_tag(),
        exp.as_str(),
        entry.location_display(),
        content
    ))
}

/// 【内置内核】【渲染跨会话记忆清单 Markdown】兼容无 `cwd` 调用，列出全局目录摘要。
///
/// 参数:
/// - `dir`: 记忆存储根目录
/// - `announced`: 本会话已由 Jev 注入的记忆名集合
///
/// 返回:
/// - 格式化后的 Markdown 字符串
pub fn render_memory_list_markdown(dir: &Path, announced: &BTreeSet<String>) -> String {
    render_scoped_memory_list_markdown(dir, None, None, announced, None)
}

/// 【内置内核】【渲染双作用域跨会话记忆清单 Markdown】汇总项目级与全局级记忆、目录路径与压缩提炼开关状态。
///
/// 参数:
/// - `dir`: 记忆存储总根目录
/// - `cwd`: 当前工作区目录（为空时仅展示全局记忆）
/// - `filter`: 可选作用域过滤（`None` 表示全部）
/// - `announced`: 本会话已由 Jev 注入的记忆键集合
/// - `distill_cfg`: 可选压缩后自动提炼配置摘要
///
/// 返回:
/// - 格式化后的 Markdown 字符串
pub fn render_scoped_memory_list_markdown(
    dir: &Path,
    cwd: Option<&str>,
    filter: Option<MemoryScope>,
    announced: &BTreeSet<String>,
    distill_cfg: Option<&MemoryDistillConfig>,
) -> String {
    let items = list_scoped_memory_summaries(dir, cwd, filter);
    let proj_count = items
        .iter()
        .filter(|m| m.scope == MemoryScope::Project)
        .count();
    let glob_count = items
        .iter()
        .filter(|m| m.scope == MemoryScope::Global)
        .count();
    let scope_desc = match filter {
        None => format!("全部（项目 {proj_count} · 全局 {glob_count}）"),
        Some(MemoryScope::Project) => format!("仅项目（{proj_count}）"),
        Some(MemoryScope::Global) => format!("仅全局（{glob_count}）"),
    };
    let mut out = format!(
        "**跨会话记忆管理（共 {} 条 · {scope_desc}）**\n- 全局目录：`{}`\n",
        items.len(),
        dir.display()
    );
    if let Some((identity, proj_dir)) = cwd.and_then(|c| resolve_project_memory_dir(dir, c)) {
        out.push_str(&format!(
            "- 项目目录（{}）：`{}`\n",
            identity.label,
            proj_dir.display()
        ));
    }
    if let Some(cfg) = distill_cfg {
        let state = if cfg.auto_distill_on_compaction {
            "开启"
        } else {
            "关闭"
        };
        let model = cfg
            .model
            .as_deref()
            .unwrap_or("跟随标题模型 / 当前会话模型");
        out.push_str(&format!("- 压缩后自动提炼：`{state}`（模型：`{model}`）\n"));
    }

    if items.is_empty() {
        out.push_str(
            "\n（当前范围尚无已保存的跨会话记忆，可使用 `/memory add [--project|--global] <名称> <内容>` 创建）\n",
        );
    } else {
        out.push_str(
            "\n| 作用域 | 名称 | 本会话状态 | 更新时间 | 摘要 |\n| --- | --- | --- | --- | --- |\n",
        );
        for item in &items {
            let scoped_key = item.scope.scoped_key(&item.name);
            let is_announced = announced.contains(&scoped_key)
                || (item.scope == MemoryScope::Global && announced.contains(&item.name));
            let state = if is_announced { "已注入" } else { "-" };
            out.push_str(&format!(
                "| {} | `{}` | {} | `{}` | {} |\n",
                item.scope.label_zh(),
                item.name,
                state,
                item.updated_at,
                clip_table_cell(&item.summary, 44),
            ));
        }
    }
    out.push_str(
        "\n用法：`/memory`（交互面板）· `/memory list [project|global]` · `/memory show [project:|global:]<名>` · `/memory search [project|global] <关键词>` · `/memory add|append [--project|--global] <名> <正文>` · `/memory delete [project:|global:]<名>` · `/memory distill [on|off|model <键|default>|status]` · `/memory dir`",
    );
    out
}

/// 【内置内核】【处理内核 `/skills` 斜杠命令】支持查看列表、查看全文、修改单技能/来源默认暴露态并持久化至 `models.json`。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `arg`: `/skills` 后附带参数
///
/// 返回:
/// - 面向用户展示的 Markdown 文本
pub async fn handle_skills_slash(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    arg: &str,
) -> String {
    let trimmed = arg.trim();
    let (sub, rest) = split_first_word(trimmed);

    // 1. 查看技能列表与策略摘要
    if trimmed.is_empty() || sub.eq_ignore_ascii_case("list") || sub.eq_ignore_ascii_case("status")
    {
        let guard = session.lock().await;
        return render_skills_summary_markdown(
            &guard.cwd,
            &guard.skill_policy,
            guard.jev_routing_enabled,
            &guard.tool_visibility.loaded_skills,
            &guard.tool_visibility.announced_skills,
        );
    }

    // 2. 查看单条技能全文
    if sub.eq_ignore_ascii_case("show")
        || sub.eq_ignore_ascii_case("read")
        || sub.eq_ignore_ascii_case("cat")
    {
        let guard = session.lock().await;
        return match render_skill_detail_markdown(
            &guard.cwd,
            rest,
            &guard.skill_policy,
            guard.jev_routing_enabled,
        ) {
            Ok(md) => md,
            Err(err) => err,
        };
    }

    // 3. 重新从磁盘加载 models.json 技能策略
    if sub.eq_ignore_ascii_case("reload") {
        if let Err(err) = runtime.config.reload_from_disk(false) {
            return format!("重载技能策略失败：{err}");
        }
        let next_policy = runtime.skill_policy();
        let mut guard = session.lock().await;
        guard.skill_policy = next_policy;
        guard.pending_disk_context_refresh = true;
        return render_skills_summary_markdown(
            &guard.cwd,
            &guard.skill_policy,
            guard.jev_routing_enabled,
            &guard.tool_visibility.loaded_skills,
            &guard.tool_visibility.announced_skills,
        );
    }

    // 4. 修改单技能暴露档位：`/skills set <name> <index|name_only|jev_route|hidden>`
    if sub.eq_ignore_ascii_case("set") {
        let (skill_name, mode_raw) = split_first_word(rest);
        let Some(exp) = SkillExposure::parse(mode_raw) else {
            return "用法：`/skills set <技能名> <index|name_only|jev_route|hidden>`".into();
        };
        if skill_name.is_empty() {
            return "用法：`/skills set <技能名> <index|name_only|jev_route|hidden>`".into();
        }
        let mut next_policy = { session.lock().await.skill_policy.clone() };
        next_policy.set_skill_override(skill_name, exp);
        return apply_and_persist_skill_policy(
            runtime,
            session,
            next_policy,
            format!("已将技能 `{skill_name}` 暴露档位设为 `{}`", exp.as_str()),
        )
        .await;
    }

    // 5. 清除单技能显式覆盖：`/skills reset <name>`
    if sub.eq_ignore_ascii_case("reset") || sub.eq_ignore_ascii_case("clear") {
        let skill_name = rest.trim();
        if skill_name.is_empty() {
            return "用法：`/skills reset <技能名>`".into();
        }
        let mut next_policy = { session.lock().await.skill_policy.clone() };
        next_policy.clear_skill_override(skill_name);
        return apply_and_persist_skill_policy(
            runtime,
            session,
            next_policy,
            format!("已重置技能 `{skill_name}` 为来源默认暴露档位"),
        )
        .await;
    }

    // 6. 修改内置/外部默认暴露档位：`/skills default <builtin|external> <exposure|reset>`
    if sub.eq_ignore_ascii_case("default") {
        let (scope, mode_raw) = split_first_word(rest);
        let builtin = match scope.to_ascii_lowercase().as_str() {
            "builtin" | "sai" | "internal" | "内置" => true,
            "external" | "ext" | "workspace" | "user" | "外部" => false,
            _ => {
                return "用法：`/skills default <builtin|external> <index|name_only|jev_route|hidden|reset>`"
                    .into();
            }
        };
        let next_exp = if mode_raw.eq_ignore_ascii_case("reset")
            || mode_raw.eq_ignore_ascii_case("default")
        {
            None
        } else {
            let Some(parsed) = SkillExposure::parse(mode_raw) else {
                return "用法：`/skills default <builtin|external> <index|name_only|jev_route|hidden|reset>`"
                    .into();
            };
            Some(parsed)
        };
        let mut next_policy = { session.lock().await.skill_policy.clone() };
        next_policy.set_source_default(builtin, next_exp);
        let scope_label = if builtin {
            "内置技能"
        } else {
            "外部技能"
        };
        let val_label = next_exp.map_or("index(缺省)", SkillExposure::as_str);
        return apply_and_persist_skill_policy(
            runtime,
            session,
            next_policy,
            format!("已将{scope_label}默认暴露档位设为 `{val_label}`"),
        )
        .await;
    }

    "用法：`/skills [list|show <名>|set <名> <index|name_only|jev_route|hidden>|reset <名>|default <builtin|external> <档位|reset>|reload]`".into()
}

/// 【内置内核】【处理内核 `/memory` 斜杠命令】支持双作用域（项目 / 全局）记忆的列表、查看、
/// BM25 搜索、新增、追加、删除、目录查看以及压缩后自动提炼开关与模型配置。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `arg`: `/memory` 后附带参数
///
/// 返回:
/// - 面向用户展示的 Markdown 文本
pub async fn handle_memory_slash(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    arg: &str,
) -> String {
    let dir = &runtime.memories_dir;
    let trimmed = arg.trim();
    let (sub, rest) = split_first_word(trimmed);
    let (cwd, announced) = {
        let guard = session.lock().await;
        (
            guard.cwd.clone(),
            guard.tool_visibility.announced_memories.clone(),
        )
    };
    let cwd_opt = (!cwd.trim().is_empty()).then_some(cwd.as_str());

    // 1. 列出全部或指定作用域跨会话记忆
    if trimmed.is_empty()
        || sub.eq_ignore_ascii_case("list")
        || sub.eq_ignore_ascii_case("ls")
        || MemoryScope::parse(sub).is_some()
    {
        let filter = if MemoryScope::parse(sub).is_some() {
            MemoryScope::parse(sub)
        } else {
            parse_scope_filter_token(rest)
        };
        let distill_cfg = runtime.memory_distill_config();
        return render_scoped_memory_list_markdown(
            dir,
            cwd_opt,
            filter,
            &announced,
            Some(&distill_cfg),
        );
    }

    // 2. 输出全局与当前项目记忆目录路径
    if sub.eq_ignore_ascii_case("dir") || sub.eq_ignore_ascii_case("path") {
        let mut out = format!("- 全局记忆目录：`{}`", dir.display());
        if let Some((identity, proj_dir)) = cwd_opt.and_then(|c| resolve_project_memory_dir(dir, c))
        {
            out.push_str(&format!(
                "\n- 项目记忆目录（{}）：`{}`",
                identity.label,
                proj_dir.display()
            ));
        }
        return out;
    }

    // 3. 查看或切换压缩后自动提炼配置
    if sub.eq_ignore_ascii_case("distill") {
        return handle_memory_distill_subcommand(runtime, rest);
    }

    // 4. 查看单条记忆完整正文（支持 `project:name` / `global:name` 或前置作用域参数）
    if sub.eq_ignore_ascii_case("show")
        || sub.eq_ignore_ascii_case("read")
        || sub.eq_ignore_ascii_case("cat")
    {
        let (scope_opt, name) = parse_leading_scope_flag(rest);
        let target = name.trim();
        if target.is_empty() {
            return "用法：`/memory show [project:|global:]<名称>`".into();
        }
        return match read_scoped_memory(dir, cwd_opt, target, scope_opt) {
            Ok((scope, key, body)) => {
                format!("### Memory [{}]: `{key}`\n\n{body}", scope.label_zh())
            }
            Err(err) => err,
        };
    }

    // 5. 双作用域 BM25 关键词搜索
    if sub.eq_ignore_ascii_case("search") || sub.eq_ignore_ascii_case("find") {
        let (scope_opt, query_rest) = parse_leading_scope_flag(rest);
        let query = query_rest.trim();
        if query.is_empty() {
            return "用法：`/memory search [project|global] <关键词>`".into();
        }
        return render_scoped_memory_search_markdown(dir, cwd_opt, scope_opt, query);
    }

    // 6. 新增/覆写或追加记忆（默认写入当前项目记忆，无工作区时写入全局；支持 `--project`/`--global`/`project:`/`global:`）
    if sub.eq_ignore_ascii_case("add")
        || sub.eq_ignore_ascii_case("write")
        || sub.eq_ignore_ascii_case("set")
        || sub.eq_ignore_ascii_case("append")
    {
        let append = sub.eq_ignore_ascii_case("append");
        let (flag_scope, after_flag) = parse_leading_scope_flag(rest);
        let (raw_name, content) = split_first_word(after_flag);
        if raw_name.is_empty() || content.is_empty() {
            return format!(
                "用法：`/memory {} [--project|--global] <名称> <内容>`",
                if append { "append" } else { "add" }
            );
        }
        let (prefix_scope, pure_name) = split_scoped_name(raw_name);
        let target_scope = flag_scope.or(prefix_scope).unwrap_or_else(|| {
            if cwd_opt.is_some() {
                MemoryScope::Project
            } else {
                MemoryScope::Global
            }
        });
        return match write_scoped_memory(dir, cwd_opt, target_scope, pure_name, content, append) {
            Ok((scope, key, path)) => {
                let verb = if append { "追加" } else { "保存" };
                format!(
                    "已{verb}{}记忆 `{key}`（`{}`）。",
                    scope.label_zh(),
                    path.display()
                )
            }
            Err(err) => err,
        };
    }

    // 7. 删除记忆并同步清理当前会话已宣告集合
    if sub.eq_ignore_ascii_case("delete")
        || sub.eq_ignore_ascii_case("del")
        || sub.eq_ignore_ascii_case("rm")
    {
        let (scope_opt, name_rest) = parse_leading_scope_flag(rest);
        let name = name_rest.trim();
        if name.is_empty() {
            return "用法：`/memory delete [project:|global:]<名称>`".into();
        }
        return match delete_scoped_memory(dir, cwd_opt, scope_opt, name) {
            Ok((scope, key)) => {
                let mut guard = session.lock().await;
                let removed_scoped = guard
                    .tool_visibility
                    .announced_memories
                    .remove(&scope.scoped_key(&key));
                let removed_bare = scope == MemoryScope::Global
                    && guard.tool_visibility.announced_memories.remove(&key);
                if removed_scoped || removed_bare {
                    persist_tool_visibility(&mut guard, runtime);
                }
                format!("已删除{}记忆 `{key}`。", scope.label_zh())
            }
            Err(err) => err,
        };
    }

    "用法：`/memory [list [project|global]|show [project:|global:]<名>|search [project|global] <关键词>|add|append [--project|--global] <名> <正文>|delete [project:|global:]<名>|distill [on|off|model <键|default>|status]|dir]`".into()
}

/// 执行纯 Rust BM25 全局记忆检索并输出 Markdown 列表（兼容无 `cwd` 调用）。
pub fn render_memory_search_markdown(dir: &Path, query: &str) -> String {
    render_scoped_memory_search_markdown(dir, None, None, query)
}

/// 【内置内核】【双作用域 BM25 记忆检索 Markdown】在项目与全局记忆范围内检索并带作用域徽章输出。
///
/// 参数:
/// - `dir`: 记忆存储总根目录
/// - `cwd`: 当前工作区目录
/// - `filter`: 可选作用域过滤
/// - `query`: 检索关键词
///
/// 返回:
/// - Markdown 检索结果文本
pub fn render_scoped_memory_search_markdown(
    dir: &Path,
    cwd: Option<&str>,
    filter: Option<MemoryScope>,
    query: &str,
) -> String {
    let hits = search_scoped_memories_bm25(dir, cwd, filter, query, 8);
    if hits.is_empty() {
        return format!("未找到与 `{query}` 匹配的跨会话记忆。");
    }
    let mut out = format!("**记忆检索：`{query}`（命中 {} 条）**\n", hits.len());
    for (meta, body, score) in hits {
        let excerpt: String = body.chars().take(240).collect();
        out.push_str(&format!(
            "\n- **[{}] `{}`**（score {:.2} · `{}`）\n  {}\n",
            meta.scope.label_zh(),
            meta.name,
            score,
            meta.updated_at,
            excerpt.replace('\n', " ")
        ));
    }
    out
}

/// 处理 `/memory distill [status|on|off|model <key|default>]` 子命令并按需持久化到 `models.json`。
fn handle_memory_distill_subcommand(runtime: &LoopRuntime, rest: &str) -> String {
    let trimmed = rest.trim();
    let (action, value) = split_first_word(trimmed);
    let mut cfg = runtime.memory_distill_config();

    if trimmed.is_empty() || action.eq_ignore_ascii_case("status") {
        let state = if cfg.auto_distill_on_compaction {
            "开启"
        } else {
            "关闭"
        };
        let model = cfg
            .model
            .as_deref()
            .unwrap_or("跟随标题模型 / 当前会话模型");
        return format!(
            "**压缩后自动记忆提炼**\n- 状态：`{state}`\n- 提炼模型：`{model}`\n- 用法：`/memory distill on` · `/memory distill off` · `/memory distill model <provider/model|default>`"
        );
    }

    let summary = if matches!(
        action.to_ascii_lowercase().as_str(),
        "on" | "enable" | "true" | "1" | "开"
    ) {
        cfg.auto_distill_on_compaction = true;
        "已开启压缩后自动记忆提炼".to_string()
    } else if matches!(
        action.to_ascii_lowercase().as_str(),
        "off" | "disable" | "false" | "0" | "关"
    ) {
        cfg.auto_distill_on_compaction = false;
        "已关闭压缩后自动记忆提炼".to_string()
    } else if action.eq_ignore_ascii_case("model") {
        let m = value.trim();
        if m.is_empty() {
            return "用法：`/memory distill model <provider/model|default>`".into();
        }
        if matches!(
            m.to_ascii_lowercase().as_str(),
            "default" | "auto" | "clear" | "none" | "reset"
        ) {
            cfg.model = None;
            "已将记忆提炼模型重置为跟随标题模型 / 当前会话模型".to_string()
        } else {
            cfg.model = Some(m.to_string());
            format!("已将记忆提炼模型设为 `{m}`")
        }
    } else {
        return "用法：`/memory distill [status|on|off|model <provider/model|default>]`".into();
    };

    let normalized = cfg.normalized();
    runtime.config.set_memory_distill(normalized.clone());
    let launch = runtime.config.launch();
    let save_path = launch.models_path.clone().or_else(|| {
        (!launch.ephemeral && !cfg!(test))
            .then(crate::paths::kernel_models_path)
            .flatten()
    });
    if let Some(path) = save_path {
        match save_memory_distill_config(&path, &normalized) {
            Ok(_) => format!(
                "{summary}，已持久化至 `{}` 并即时生效。",
                crate::kernel::config_store::agent_config_path(&path).display()
            ),
            Err(err) => format!("{summary}（仅当前会话生效，写盘失败：{err}）。"),
        }
    } else {
        format!("{summary}（当前会话已即时生效）。")
    }
}

/// 解析参数前导作用域标志（如 `--project` / `--global` / `project` / `global`），仅当后方仍有参数时消费裸词。
fn parse_leading_scope_flag(input: &str) -> (Option<MemoryScope>, &str) {
    let (first, rest) = split_first_word(input);
    if first.is_empty() {
        return (None, input);
    }
    if let Some(stripped) = first.strip_prefix("--").or_else(|| first.strip_prefix('-'))
        && let Some(scope) = MemoryScope::parse(stripped)
    {
        return (Some(scope), rest);
    }
    if !rest.is_empty()
        && let Some(scope) = MemoryScope::parse(first)
    {
        return (Some(scope), rest);
    }
    (None, input)
}

fn parse_scope_filter_token(input: &str) -> Option<MemoryScope> {
    let (first, _) = split_first_word(input);
    let stripped = first
        .strip_prefix("--")
        .or_else(|| first.strip_prefix('-'))
        .unwrap_or(first);
    if stripped.eq_ignore_ascii_case("all") || stripped == "全部" {
        return None;
    }
    MemoryScope::parse(stripped)
}

async fn apply_and_persist_skill_policy(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    next_policy: SkillPolicyConfig,
    summary_prefix: String,
) -> String {
    let launch = runtime.config.launch();
    let save_path = launch.models_path.clone().or_else(|| {
        (!launch.ephemeral)
            .then(crate::paths::kernel_models_path)
            .flatten()
    });
    let persist_note = if let Some(path) = save_path {
        match save_skill_policy(&path, &next_policy) {
            Ok(()) => {
                let _ = runtime.config.reload_from_disk(false);
                format!(
                    "，已持久化至 `{}` 并热生效。",
                    crate::kernel::config_store::agent_config_path(&path).display()
                )
            }
            Err(err) => format!("（仅当前会话生效，写盘失败：{err}）。"),
        }
    } else {
        "（当前会话已即时生效）。".into()
    };
    let mut guard = session.lock().await;
    guard.skill_policy = next_policy;
    guard.pending_disk_context_refresh = true;
    format!("{summary_prefix}{persist_note}")
}

fn split_first_word(input: &str) -> (&str, &str) {
    let trimmed = input.trim();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (trimmed[..idx].trim(), trimmed[idx..].trim()),
        None => (trimmed, ""),
    }
}

fn clip_table_cell(text: &str, max_chars: usize) -> String {
    let clean = text.replace('|', "\\|").replace(['\r', '\n'], " ");
    let trimmed = clean.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars).collect();
        format!("{head}…")
    }
}
