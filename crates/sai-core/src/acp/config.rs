//! 【ACP 配置】【共享持久化模型】管理跨 TUI 与 Winc GUI 共享的 ACP 后端配置，
//! 支持自定义每个 ACP 后端的「入口命令（entryCommand）」与「启动命令（launchCommand）」，
//! 新增任意自定义 ACP 后端，以及配置默认启动后端（`defaultBackend`）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::backend::{
    ResolvedAcpSpec, infer_acp_label, parse_command_line, program_exists, split_command_tokens,
};
use super::env::{normalize_acp_env_map, validate_acp_env_map};

/// 内置可配置的外部 ACP 后端预设 ID 列表（按展示顺序排列）。
pub const BUILTIN_ACP_PRESET_IDS: [&str; 5] = ["agy", "codex", "claude", "gemini", "opencode"];

/// 持久化于 `acp.json` 的统一 ACP 配置结构。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfig {
    /// 默认启动后端 ID（如 `"builtin"` / `"agy"` / `"codex"` / `"claude"` / 自定义 ID；留空回退 `"builtin"`）
    #[serde(
        default,
        alias = "default_backend",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_backend: Option<String>,
    /// 可选全局自定义 ACP 入口命令（可执行程序路径或命令前缀，留空时不启用全局 custom 项）
    #[serde(
        default,
        alias = "entry_command",
        skip_serializing_if = "Option::is_none"
    )]
    pub entry_command: Option<String>,
    /// 可选全局自定义 ACP 启动命令（启动子命令/参数或完整命令）
    #[serde(
        default,
        alias = "launch_command",
        skip_serializing_if = "Option::is_none"
    )]
    pub launch_command: Option<String>,
    /// 可选全局自定义 ACP 环境变量映射（作用于 `custom` 根级项）
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// 各 ACP 后端的入口命令、启动命令与环境变量覆盖项及用户新增自定义后端
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backends: Vec<AcpBackendEntry>,
}

/// 单个 ACP 后端的可持久化配置条目。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpBackendEntry {
    /// 后端唯一标识 / 别名（如 `"agy"` / `"codex"` / `"my-acp"`）
    pub id: String,
    /// 可选展示名称（留空时回退预设名或 `id`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// ACP 入口命令（可执行程序名、路径或命令前缀，如 `"agy"` / `"npx"` / `"/usr/local/bin/my-acp"`）
    #[serde(
        default,
        alias = "entry_command",
        skip_serializing_if = "Option::is_none"
    )]
    pub entry_command: Option<String>,
    /// ACP 启动命令（子命令与参数，如 `"acp"` / `"-y @agentclientprotocol/codex-acp"`；入口留空时按完整命令行解析）
    #[serde(
        default,
        alias = "launch_command",
        skip_serializing_if = "Option::is_none"
    )]
    pub launch_command: Option<String>,
    /// 启动该 ACP 子进程时注入的环境变量键值对
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// 面向 UI 展示与编辑的有效 ACP 后端行视图（合并内置默认值与用户覆盖配置）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAcpBackend {
    /// 规范后端 ID（小写）
    pub id: String,
    /// 展示名称
    pub label: String,
    /// 当前生效的入口命令
    pub entry_command: String,
    /// 当前生效的启动命令
    pub launch_command: String,
    /// 组合后的实际执行命令行预览
    pub effective_cmd: String,
    /// 解析出的可执行程序名/路径
    pub program: String,
    /// 解析出的命令行参数列表
    pub args: Vec<String>,
    /// 启动子进程时注入的环境变量映射
    pub env: BTreeMap<String, String>,
    /// 是否属于内置预设 ID（`agy`/`codex`/`claude`/`gemini`/`opencode`）
    pub is_builtin_preset: bool,
    /// 是否已被用户自定义覆盖（或属于用户新增项）
    pub is_customized: bool,
    /// 目标入口程序在当前环境是否可执行/存在
    pub available: bool,
}

impl AcpConfig {
    /// 规范化配置并移除无意义的空覆盖项，确保写盘内容整洁最小化。
    ///
    /// 返回:
    /// - 清理并去重后的 `AcpConfig`
    pub fn normalized(&self) -> Self {
        let default_backend = normalize_opt_str(self.default_backend.as_deref())
            .map(|s| normalize_backend_key(&s))
            .filter(|s| !s.is_empty() && s != "builtin");
        let entry_command = normalize_opt_str(self.entry_command.as_deref());
        let launch_command = normalize_opt_str(self.launch_command.as_deref());
        let env = normalize_acp_env_map(&self.env);

        let mut backends: Vec<AcpBackendEntry> = Vec::new();
        for item in &self.backends {
            let id = normalize_backend_key(&item.id);
            if id.is_empty() || id == "builtin" {
                continue;
            }
            let entry_cmd = normalize_opt_str(item.entry_command.as_deref());
            let launch_cmd = normalize_opt_str(item.launch_command.as_deref());
            let label = normalize_opt_str(item.label.as_deref());
            let item_env = normalize_acp_env_map(&item.env);

            // 1. 内置预设若入口命令、启动命令、标签均等同默认且未设环境变量，则无需落盘冗余项
            if let Some((def_label, def_entry, def_launch)) = builtin_acp_preset_defaults(&id) {
                let eff_entry = entry_cmd.as_deref().unwrap_or("");
                let eff_launch = launch_cmd.as_deref().unwrap_or("");
                let label_same = label.as_deref().is_none_or(|l| l == def_label);
                let entry_same = entry_cmd.is_none() || eff_entry == def_entry;
                let launch_same = launch_cmd.is_none() || eff_launch == def_launch;
                if label_same && entry_same && launch_same && item_env.is_empty() {
                    continue;
                }
            } else if entry_cmd.is_none() && launch_cmd.is_none() {
                continue;
            }

            let cleaned = AcpBackendEntry {
                id: id.clone(),
                label: label.filter(|l| {
                    builtin_acp_preset_defaults(&id)
                        .map(|(def_lbl, _, _)| def_lbl != l)
                        .unwrap_or(true)
                }),
                entry_command: entry_cmd,
                launch_command: launch_cmd,
                env: item_env,
            };
            if let Some(existing) = backends.iter_mut().find(|b| b.id == id) {
                *existing = cleaned;
            } else {
                backends.push(cleaned);
            }
        }

        Self {
            default_backend,
            entry_command,
            launch_command,
            env,
            backends,
        }
    }

    /// 校验配置合法性（检查自定义后端 ID 格式、非空执行命令与环境变量键名）。
    ///
    /// 返回:
    /// - 全部合法返回 `Ok(())`，否则返回明确中文校验错误
    pub fn validate(&self) -> Result<(), String> {
        validate_acp_env_map(&self.env)?;
        for entry in &self.backends {
            let id = entry.id.trim();
            if id.is_empty() {
                return Err("ACP 后端 ID 不能为空".into());
            }
            if id.chars().any(char::is_whitespace) {
                return Err(format!("ACP 后端 ID `{id}` 不能包含空白字符"));
            }
            if is_builtin_kernel_alias(id) {
                return Err(format!(
                    "`{id}` 为内置内核保留名称，不能作为外部 ACP 后端 ID"
                ));
            }
            let has_cmd = normalize_opt_str(entry.entry_command.as_deref()).is_some()
                || normalize_opt_str(entry.launch_command.as_deref()).is_some();
            if !is_builtin_preset_id(id) && !has_cmd {
                return Err(format!(
                    "自定义 ACP 后端 `{id}` 必须至少配置「入口命令」或「启动命令」"
                ));
            }
            validate_acp_env_map(&entry.env)?;
        }
        Ok(())
    }

    /// 返回当前生效的默认启动后端 ID（未配置时返回 `"builtin"`）。
    pub fn effective_default_backend(&self) -> &str {
        self.default_backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("builtin")
    }

    /// 判断整份配置是否等同全默认空态。
    pub fn is_empty(&self) -> bool {
        let norm = self.normalized();
        norm.default_backend.is_none()
            && norm.entry_command.is_none()
            && norm.launch_command.is_none()
            && norm.env.is_empty()
            && norm.backends.is_empty()
    }

    /// 按规范 ID 或别名查找已配置的条目（支持 `"custom"` 回退到根级 `entry_command`/`launch_command`/`env`）。
    ///
    /// 参数:
    /// - `raw_id`: 用户输入的后端 ID 或别名
    ///
    /// 返回:
    /// - 命中时返回对应的 `AcpBackendEntry`
    pub fn find_entry(&self, raw_id: &str) -> Option<AcpBackendEntry> {
        let key = normalize_backend_key(raw_id);
        if key.is_empty() {
            return None;
        }
        if let Some(found) = self
            .backends
            .iter()
            .find(|b| normalize_backend_key(&b.id) == key)
        {
            return Some(found.clone());
        }
        if key == "custom"
            && (normalize_opt_str(self.entry_command.as_deref()).is_some()
                || normalize_opt_str(self.launch_command.as_deref()).is_some())
        {
            return Some(AcpBackendEntry {
                id: "custom".into(),
                label: Some("Custom ACP".into()),
                entry_command: self.entry_command.clone(),
                launch_command: self.launch_command.clone(),
                env: normalize_acp_env_map(&self.env),
            });
        }
        None
    }

    /// 列出全部内置预设与自定义 ACP 后端的有效配置视图（供 TUI 与 GUI 配置界面与选择器复用）。
    pub fn effective_backends(&self) -> Vec<EffectiveAcpBackend> {
        let mut rows = Vec::with_capacity(BUILTIN_ACP_PRESET_IDS.len() + self.backends.len() + 1);

        // 1. 先按固定顺序展开 5 个内置 ACP 预设并叠加用户覆盖项
        for preset_id in BUILTIN_ACP_PRESET_IDS {
            let (def_label, def_entry, def_launch) =
                builtin_acp_preset_defaults(preset_id).unwrap_or((preset_id, preset_id, ""));
            let override_entry = self.find_entry(preset_id);
            let label = override_entry
                .as_ref()
                .and_then(|e| normalize_opt_str(e.label.as_deref()))
                .unwrap_or_else(|| def_label.to_string());
            let (entry_command, launch_command, env, is_customized) = match override_entry {
                Some(e) => {
                    let has_cmd_override = normalize_opt_str(e.entry_command.as_deref()).is_some()
                        || normalize_opt_str(e.launch_command.as_deref()).is_some();
                    let (ec, lc) = if has_cmd_override {
                        (
                            e.entry_command.unwrap_or_default().trim().to_string(),
                            e.launch_command.unwrap_or_default().trim().to_string(),
                        )
                    } else {
                        (def_entry.to_string(), def_launch.to_string())
                    };
                    let env_map = normalize_acp_env_map(&e.env);
                    let changed = ec != def_entry
                        || lc != def_launch
                        || label != def_label
                        || !env_map.is_empty();
                    (ec, lc, env_map, changed)
                }
                None => (
                    def_entry.to_string(),
                    def_launch.to_string(),
                    BTreeMap::new(),
                    false,
                ),
            };
            rows.push(build_effective_row(
                preset_id.to_string(),
                label,
                entry_command,
                launch_command,
                env,
                true,
                is_customized,
            ));
        }

        // 2. 若配置了根级全局自定义入口/启动命令且未在 backends 中单独定义 custom，则补充展示
        let has_custom_in_list = self
            .backends
            .iter()
            .any(|b| normalize_backend_key(&b.id) == "custom");
        if !has_custom_in_list
            && (normalize_opt_str(self.entry_command.as_deref()).is_some()
                || normalize_opt_str(self.launch_command.as_deref()).is_some())
        {
            rows.push(build_effective_row(
                "custom".into(),
                "Custom ACP".into(),
                self.entry_command
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                self.launch_command
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                normalize_acp_env_map(&self.env),
                false,
                true,
            ));
        }

        // 3. 追加用户新增的自定义 ACP 后端条目
        for entry in &self.backends {
            let id = normalize_backend_key(&entry.id);
            if id.is_empty() || is_builtin_preset_id(&id) || is_builtin_kernel_alias(&id) {
                continue;
            }
            if rows.iter().any(|r| r.id == id) {
                continue;
            }
            let label = normalize_opt_str(entry.label.as_deref()).unwrap_or_else(|| id.clone());
            rows.push(build_effective_row(
                id,
                label,
                entry
                    .entry_command
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                entry
                    .launch_command
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                normalize_acp_env_map(&entry.env),
                false,
                true,
            ));
        }

        rows
    }

    /// 按配置更新或插入指定后端的入口命令、启动命令与环境变量。
    ///
    /// 参数:
    /// - `id`: 后端 ID
    /// - `label`: 可选显示名
    /// - `entry_command`: 入口命令
    /// - `launch_command`: 启动命令
    /// - `env`: 附加环境变量映射
    pub fn upsert_backend(
        &mut self,
        id: &str,
        label: Option<String>,
        entry_command: Option<String>,
        launch_command: Option<String>,
        env: BTreeMap<String, String>,
    ) {
        let key = normalize_backend_key(id);
        if key.is_empty() || is_builtin_kernel_alias(&key) {
            return;
        }
        let cleaned_env = normalize_acp_env_map(&env);
        let item = AcpBackendEntry {
            id: key.clone(),
            label: normalize_opt_str(label.as_deref()),
            entry_command: normalize_opt_str(entry_command.as_deref()),
            launch_command: normalize_opt_str(launch_command.as_deref()),
            env: cleaned_env.clone(),
        };
        if let Some(existing) = self
            .backends
            .iter_mut()
            .find(|b| normalize_backend_key(&b.id) == key)
        {
            *existing = item;
        } else {
            self.backends.push(item);
        }
        if key == "custom" {
            self.entry_command = normalize_opt_str(entry_command.as_deref());
            self.launch_command = normalize_opt_str(launch_command.as_deref());
            self.env = cleaned_env;
        }
    }

    /// 移除自定义后端或重置内置预设覆盖项；若原默认后端被移除则回退到 `"builtin"`。
    ///
    /// 参数:
    /// - `id`: 目标后端 ID
    ///
    /// 返回:
    /// - 存在并移除时返回 `true`
    pub fn remove_or_reset_backend(&mut self, id: &str) -> bool {
        let key = normalize_backend_key(id);
        let before = self.backends.len();
        self.backends
            .retain(|b| normalize_backend_key(&b.id) != key);
        let mut changed = self.backends.len() != before;
        if key == "custom"
            && (self.entry_command.is_some()
                || self.launch_command.is_some()
                || !self.env.is_empty())
        {
            self.entry_command = None;
            self.launch_command = None;
            self.env.clear();
            changed = true;
        }
        if !is_builtin_preset_id(&key)
            && self
                .default_backend
                .as_deref()
                .is_some_and(|d| normalize_backend_key(d) == key)
        {
            self.default_backend = None;
        }
        changed
    }

    /// 将配置中匹配的后端 ID 解析为 `ResolvedAcpSpec`（仅在命中用户覆盖或自定义条目时返回 `Some`）。
    ///
    /// 参数:
    /// - `raw_spec`: 用户输入的后端 ID / 别名
    ///
    /// 返回:
    /// - 命中配置且具备有效执行命令时返回 `Some(ResolvedAcpSpec)`
    pub fn resolve_configured_spec(&self, raw_spec: &str) -> Option<ResolvedAcpSpec> {
        let key = normalize_backend_key(raw_spec);
        let entry = self.find_entry(&key)?;
        let (program, args, raw_cmd) = combine_entry_and_launch(
            entry.entry_command.as_deref(),
            entry.launch_command.as_deref(),
        )
        .or_else(|| {
            // 内置预设仅覆盖 env（未改入口/启动命令）时，回退使用内置预设默认命令并保留 env
            let (_, def_entry, def_launch) = builtin_acp_preset_defaults(&key)?;
            combine_entry_and_launch(Some(def_entry), Some(def_launch))
        })?;
        let label = if key.is_empty() {
            infer_acp_label(&program)
        } else {
            key
        };
        let env: Vec<(String, String)> = normalize_acp_env_map(&entry.env).into_iter().collect();
        Some(ResolvedAcpSpec {
            program,
            args,
            env,
            label,
            raw_cmd,
            is_builtin: false,
        })
    }
}

/// 【ACP 配置】【合并入口命令与启动命令】将「入口命令」与「启动命令」组合成最终可执行程序与参数列表。
///
/// 合并规则：
/// 1. 仅填入口命令：按命令行拆分为 `(program, args)`
/// 2. 仅填启动命令：将启动命令作为完整命令行拆分
/// 3. 两者均填：以入口命令作为程序与前置参数，再追加启动命令参数；若启动命令首词与入口程序完全一致则自动去重
///
/// 参数:
/// - `entry`: 可选入口命令字符串
/// - `launch`: 可选启动命令字符串
///
/// 返回:
/// - 合并成功返回 `Some((program, args, display_raw_cmd))`，双空返回 `None`
pub fn combine_entry_and_launch(
    entry: Option<&str>,
    launch: Option<&str>,
) -> Option<(String, Vec<String>, String)> {
    let entry_s = entry.map(str::trim).filter(|s| !s.is_empty());
    let launch_s = launch.map(str::trim).filter(|s| !s.is_empty());

    match (entry_s, launch_s) {
        (None, None) => None,
        (Some(e), None) => {
            let (program, args) = parse_command_line(e);
            let raw = format_command_preview(&program, &args);
            Some((program, args, raw))
        }
        (None, Some(l)) => {
            let (program, args) = parse_command_line(l);
            let raw = format_command_preview(&program, &args);
            Some((program, args, raw))
        }
        (Some(e), Some(l)) => {
            let (program, mut args) = parse_command_line(e);
            let mut launch_tokens = split_command_tokens(l);
            // 1. 容错去重：当入口仅指定程序名且启动命令以同一程序名开头时（如 entry=`agy`, launch=`agy acp`）避免重复拼接
            if args.is_empty() && launch_tokens.first().is_some_and(|first| first == &program) {
                launch_tokens.remove(0);
            }
            args.extend(launch_tokens);
            let raw = format_command_preview(&program, &args);
            Some((program, args, raw))
        }
    }
}

/// 将程序名与参数格式化为可读且保留引号的命令行预览串。
///
/// 参数:
/// - `program`: 可执行程序名或路径
/// - `args`: 命令行参数列表
///
/// 返回:
/// - 拼接后的命令行字符串
pub fn format_command_preview(program: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(quote_if_needed(program));
    for arg in args {
        parts.push(quote_if_needed(arg));
    }
    parts.join(" ")
}

/// 返回指定内置 ACP 预设 ID 的默认 `(展示名称, 默认入口命令, 默认启动命令)`。
///
/// 参数:
/// - `id`: 规范化后端 ID
///
/// 返回:
/// - 匹配内置预设返回默认三元组，否则返回 `None`
pub fn builtin_acp_preset_defaults(id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match normalize_backend_key(id).as_str() {
        "agy" => Some(("Antigravity CLI", "agy", "acp")),
        "codex" => Some(("OpenAI Codex ACP", "codex-acp", "")),
        "claude" => {
            let bin = if !program_exists("claude-agent-acp") && program_exists("claude-code-acp") {
                "claude-code-acp"
            } else {
                "claude-agent-acp"
            };
            Some(("Claude Agent ACP", bin, ""))
        }
        "gemini" => Some(("Gemini CLI", "gemini", "--acp")),
        "opencode" => Some(("OpenCode", "opencode", "acp")),
        _ => None,
    }
}

/// 判断给定 ID 是否为内置 ACP 预设 ID。
pub fn is_builtin_preset_id(id: &str) -> bool {
    let key = normalize_backend_key(id);
    BUILTIN_ACP_PRESET_IDS.contains(&key.as_str())
}

/// 判断给定 ID 是否指向进程内内置内核（`builtin` / `sai` 等保留别名）。
pub fn is_builtin_kernel_alias(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "builtin" | "internal" | "native" | "sai" | "sai-kernel"
    )
}

/// 将内置别名归一为规范后端 ID（例如 `"antigravity"` -> `"agy"`、`"codex-acp"` -> `"codex"`）。
///
/// 参数:
/// - `raw`: 原始后端别名或 ID
///
/// 返回:
/// - 规范化后的小写 ID
pub fn normalize_backend_key(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "builtin" | "internal" | "native" | "sai" | "sai-kernel" => "builtin".into(),
        "agy" | "antigravity" => "agy".into(),
        "codex" | "codex-acp" => "codex".into(),
        "claude" | "claude-acp" | "claude-agent-acp" | "claude-code-acp" => "claude".into(),
        "gemini" | "gemini-acp" => "gemini".into(),
        "opencode" | "opencode-acp" => "opencode".into(),
        _ => lower,
    }
}

fn build_effective_row(
    id: String,
    label: String,
    entry_command: String,
    launch_command: String,
    env: BTreeMap<String, String>,
    is_builtin_preset: bool,
    is_customized: bool,
) -> EffectiveAcpBackend {
    let (program, args, effective_cmd) =
        combine_entry_and_launch(Some(&entry_command), Some(&launch_command))
            .unwrap_or_else(|| (String::new(), Vec::new(), String::new()));
    let available = !program.is_empty() && program_exists(&program);
    EffectiveAcpBackend {
        id,
        label,
        entry_command,
        launch_command,
        effective_cmd,
        program,
        args,
        env,
        is_builtin_preset,
        is_customized,
        available,
    }
}

fn normalize_opt_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn quote_if_needed(token: &str) -> String {
    if token.is_empty() {
        return "\"\"".into();
    }
    if token.chars().any(|c| c.is_whitespace() || c == '"') {
        let escaped = token.replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        token.to_string()
    }
}
