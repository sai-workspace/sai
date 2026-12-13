//! 【Personal Agent】【Bot-as-a-Folder 持久化存储】每个命名 Bot 对应本地磁盘上的独立目录：
//! `bots/<bot-id>/{bot.json, SOUL.md, MEMORY.md, skills/, .memory-backups/}`。
//! - 人类可读、便于版本管理与离线迁移；
//! - 密钥与 OAuth 凭据严禁写入 `bot.json`，统一由 `SecretsBroker` 独立保管；
//! - 更新 `MEMORY.md` 时自动保留前版备份快照，支持一键 `undo_memory` 回滚。

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;

use super::automations::{AutomationSpec, LookAroundConfig, MemoryUpkeepConfig};
use super::policy::{BotPermissionMode, EgressPolicy, PolicyEngine, PolicyRule, ScopedGrant};
use super::secrets::redact_secrets;

/// Personal Bot 运行角色模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRoleMode {
    /// 常驻协调器默认保留 Bash 和 Worker，长命令自动转入后台，写盘任务优先委派给 Worker。
    #[default]
    Coordinator,
    /// 直连执行模式（逃生舱）：主会话允许直接调用本地工具执行任务
    Direct,
}

/// 单个 Bot 的核心元数据与安全策略配置（持久化为 `bot.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotConfig {
    /// 目录与路由唯一标识（小写字母、数字、`-`、`_`）
    pub id: String,
    /// 显示名称
    pub name: String,
    /// 一句话职责描述
    #[serde(default)]
    pub description: String,
    /// 绑定的执行后端标识（`"builtin"` / `"codex"` / `"claude"` 或自定义 ACP ID）
    #[serde(default = "default_backend")]
    pub backend: String,
    /// 可选指定模型（`provider/model`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 显式授权该 Bot 访问的本地工作区目录白名单
    #[serde(default)]
    pub workspaces: Vec<PathBuf>,
    /// 默认权限模式（未指定时回落至 `Ask`）
    #[serde(default)]
    pub permission_mode: BotPermissionMode,
    /// 运行角色模式（默认 `Coordinator` 常驻非阻塞协调器）
    #[serde(default)]
    pub role_mode: BotRoleMode,
    /// `sai daemon` 启动时是否自动拉起该 Bot 进入常驻在线状态
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// Bot 启动上线后是否自动接入已登录的 IM 渠道（如微信）
    #[serde(default = "default_true")]
    pub auto_connect_im: bool,
    /// 协调器模式下的自定义自禁工具列表（为空时使用内置默认自禁集合，绝不限制下派 Worker）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordinator_self_deny: Vec<String>,
    /// 该 Bot 允许同时存活的最大 Worker 并发数
    #[serde(default = "default_max_concurrent_workers")]
    pub max_concurrent_workers: usize,
    /// 该 Bot 单日允许派生的最大 Worker 次数（反失控成本熔断）
    #[serde(default = "default_max_daily_worker_spawns")]
    pub max_daily_worker_spawns: usize,
    /// 允许通过外部渠道（微信/Slack/GitHub）向该 Bot 派活的发送者白名单；留空表示仅限本机所有者
    #[serde(default)]
    pub who_can_ask: Vec<String>,
    /// 每个 Bot 独立的消息、事项与推送偏好。旧档案沿用原有行为。
    #[serde(default)]
    pub preferences: super::preferences::BotPreferences,
    /// 自定义声明式权限规则
    #[serde(default)]
    pub policy_rules: Vec<PolicyRule>,
    /// 已授予的作用域临时/会话/任务权限
    #[serde(default)]
    pub grants: Vec<ScopedGrant>,
    /// 后台任务的出站网络域名策略
    #[serde(default)]
    pub egress: EgressPolicy,
    /// 只读巡检配置（`Look around`）
    #[serde(default)]
    pub look_around: LookAroundConfig,
    /// 夜间/空闲无工具记忆整理配置（`Memory upkeep`）
    #[serde(default)]
    pub memory_upkeep: MemoryUpkeepConfig,
    /// 显式配置的例行自动化任务
    #[serde(default)]
    pub automations: Vec<AutomationSpec>,
    /// 是否启用该 Bot
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最近更新时间
    pub updated_at: DateTime<Utc>,
}

impl BotConfig {
    /// 【个人助手】【创建工作区助手】接收标识、名称和说明，返回允许编辑项目文件的本地助手配置。
    pub fn new_workspace(id: &str, name: &str, description: &str) -> Result<Self> {
        let mut config = Self::new_safe(id, name, description)?;
        config.permission_mode = BotPermissionMode::AcceptEdits;
        Ok(config)
    }

    /// 创建一份默认安全（`Ask` 权限 + 开启 Egress 白名单 + 默认不向外开放）的 Bot 配置。
    ///
    /// 参数:
    /// - `id`: Bot 唯一标识（内部会执行规范化校验）
    /// - `name`: Bot 显示名称
    /// - `description`: Bot 职责描述
    ///
    /// 返回:
    /// - 合法的 [`BotConfig`]，若 ID 非法则返回错误
    pub fn new_safe(id: &str, name: &str, description: &str) -> Result<Self> {
        let clean_id = sanitize_bot_id(id)?;
        let now = Utc::now();
        Ok(Self {
            id: clean_id.clone(),
            name: if name.trim().is_empty() {
                clean_id
            } else {
                name.trim().to_owned()
            },
            description: description.trim().to_owned(),
            backend: default_backend(),
            model: None,
            workspaces: Vec::new(),
            permission_mode: BotPermissionMode::Ask,
            role_mode: BotRoleMode::Coordinator,
            auto_start: true,
            auto_connect_im: true,
            coordinator_self_deny: Vec::new(),
            max_concurrent_workers: default_max_concurrent_workers(),
            max_daily_worker_spawns: default_max_daily_worker_spawns(),
            who_can_ask: Vec::new(),
            preferences: Default::default(),
            policy_rules: Vec::new(),
            grants: Vec::new(),
            egress: EgressPolicy::default(),
            look_around: LookAroundConfig::default(),
            memory_upkeep: MemoryUpkeepConfig::default(),
            automations: Vec::new(),
            enabled: true,
            created_at: now,
            updated_at: now,
        })
    }

    /// 构造与该 Bot 配置对应的运行时策略裁决引擎。
    ///
    /// 返回:
    /// - [`PolicyEngine`] 实例
    pub fn policy_engine(&self) -> PolicyEngine {
        PolicyEngine {
            mode: self.permission_mode,
            rules: self.policy_rules.clone(),
            grants: self.grants.clone(),
            egress: self.egress.clone(),
        }
    }

    /// 判断来自外部渠道的发送者 `sender_id` 是否在 `who_can_ask` 授权名单内。
    ///
    /// 参数:
    /// - `sender_id`: 外部发送者标识（如微信/Slack 用户 ID）
    /// - `is_local_owner`: 是否为本机所有者本人发起
    ///
    /// 返回:
    /// - 允许派活返回 `true`
    pub fn allows_requester(&self, sender_id: &str, is_local_owner: bool) -> bool {
        if is_local_owner {
            return true;
        }
        let target = sender_id.trim();
        !self.preferences.sharing_paused
            && !target.is_empty()
            && self
                .who_can_ask
                .iter()
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(target))
    }
}

/// 内存中完整的 Bot 档案视图（配置 + `SOUL.md` + `MEMORY.md` + 目录路径）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotProfile {
    pub config: BotConfig,
    pub soul: String,
    pub memory: String,
    pub dir: PathBuf,
}

/// 单条记忆历史备份元数据（用于一键 Undo 回滚）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryBackup {
    pub filename: String,
    pub path: PathBuf,
    pub size_bytes: u64,
}

/// Bot-as-a-Folder 磁盘仓储。
#[derive(Debug, Clone)]
pub struct BotStore {
    root: PathBuf,
}

impl BotStore {
    /// 以指定根目录创建 [`BotStore`]。
    ///
    /// 参数:
    /// - `root`: Bot 存放根目录
    ///
    /// 返回:
    /// - `BotStore` 实例
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// 以默认用户配置目录创建 [`BotStore`]。
    pub fn default_store() -> Self {
        Self::new(crate::paths::kernel_bots_dir())
    }

    /// 返回仓储根目录路径。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回指定 Bot 的专属目录路径。
    pub fn bot_dir(&self, bot_id: &str) -> Result<PathBuf> {
        let id = sanitize_bot_id(bot_id)?;
        Ok(self.root.join(id))
    }

    /// 返回指定 Bot 唯一持久化主会话的 JSONL 存储路径（`bots/<bot-id>/session.jsonl`）。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    ///
    /// 返回:
    /// - 主会话 JSONL 绝对路径
    pub fn bot_session_path(&self, bot_id: &str) -> Result<PathBuf> {
        Ok(self.bot_dir(bot_id)?.join("session.jsonl"))
    }

    /// 返回指定 Bot 的运行态目录路径（存放交付账本与断点标记：`bots/<bot-id>/runtime`）。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    ///
    /// 返回:
    /// - 运行态目录路径
    pub fn bot_runtime_dir(&self, bot_id: &str) -> Result<PathBuf> {
        Ok(self.bot_dir(bot_id)?.join("runtime"))
    }

    /// 将一条长期事实或压缩前记忆快照追加写入当日分片日记（`bots/<bot-id>/memory/YYYY-MM-DD.md`）。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    /// - `note`: 待记录正文（写入前自动执行凭据模式脱敏）
    ///
    /// 返回:
    /// - 写入成功的日记文件路径
    pub fn append_daily_memory_note(&self, bot_id: &str, note: &str) -> Result<PathBuf> {
        use std::io::Write;
        let dir = self.bot_dir(bot_id)?.join("memory");
        std::fs::create_dir_all(&dir)?;
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let path = dir.join(format!("{today}.md"));
        let sanitized = redact_secrets(note.trim());
        if sanitized.is_empty() {
            return Ok(path);
        }
        let ts = Utc::now().format("%H:%M:%S").to_string();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("打开 Bot 日记文件失败: {}", path.display()))?;
        writeln!(file, "\n### {ts} UTC\n{sanitized}\n")?;
        Ok(path)
    }

    /// 创建一个新的 Bot 目录并落盘 `bot.json`、`SOUL.md`、`MEMORY.md` 与 `skills/`。
    ///
    /// 参数:
    /// - `config`: 初始 Bot 配置
    /// - `soul`: 初始 `SOUL.md` 文本（为空时写入简洁模板）
    /// - `memory`: 初始 `MEMORY.md` 文本
    ///
    /// 返回:
    /// - 创建完成的 [`BotProfile`]
    pub fn create_bot(&self, config: BotConfig, soul: &str, memory: &str) -> Result<BotProfile> {
        let dir = self.bot_dir(&config.id)?;
        anyhow::ensure!(
            !dir.join("bot.json").exists(),
            "Bot `{}` 已存在，请更换标识或直接编辑",
            config.id
        );
        // 1. 初始化 Bot 目录、局部技能目录与记忆备份目录
        std::fs::create_dir_all(dir.join("skills"))?;
        std::fs::create_dir_all(dir.join(".memory-backups"))?;

        // 2. 原子写入配置与纯文本 Markdown 状态文件
        let soul_text = if soul.trim().is_empty() {
            default_soul_template(&config.name, &config.description)
        } else {
            soul.to_owned()
        };
        write_atomic(
            &dir.join("bot.json"),
            &serde_json::to_string_pretty(&config)?,
        )?;
        write_atomic(&dir.join("SOUL.md"), &soul_text)?;
        write_atomic(&dir.join("MEMORY.md"), memory)?;

        Ok(BotProfile {
            config,
            soul: soul_text,
            memory: memory.to_owned(),
            dir,
        })
    }

    /// 读取指定 Bot 的完整档案。
    ///
    /// 参数:
    /// - `bot_id`: Bot 唯一标识
    ///
    /// 返回:
    /// - 存在时返回 `Ok(Some(BotProfile))`，不存在返回 `Ok(None)`
    pub fn load_bot(&self, bot_id: &str) -> Result<Option<BotProfile>> {
        let dir = self.bot_dir(bot_id)?;
        let cfg_path = dir.join("bot.json");
        // 【个人助手】【档案读取】恢复会话和主动读取使用相同的文件边界
        check_path(&dir, true)?;
        for file in [&cfg_path, &dir.join("SOUL.md"), &dir.join("MEMORY.md")] {
            check_path(file, false)?;
        }
        if !cfg_path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&cfg_path)
            .with_context(|| format!("读取 Bot 配置失败：{}", cfg_path.display()))?;
        let config: BotConfig = serde_json::from_str(&raw)
            .with_context(|| format!("解析 Bot 配置 JSON 失败：{}", cfg_path.display()))?;
        ensure!(
            config.id == sanitize_bot_id(bot_id)?,
            "Bot 档案标识与目录不匹配"
        );
        let soul = std::fs::read_to_string(dir.join("SOUL.md")).unwrap_or_default();
        let memory = std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_default();
        Ok(Some(BotProfile {
            config,
            soul,
            memory,
            dir,
        }))
    }

    /// 枚举当前仓储下全部合法 Bot 档案（按 `id` 升序排列）。
    ///
    /// 返回:
    /// - 已排序的 [`BotProfile`] 列表
    pub fn list_bots(&self) -> Result<Vec<BotProfile>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(id) = name.to_str() else {
                continue;
            };
            if let Ok(Some(profile)) = self.load_bot(id) {
                out.push(profile);
            }
        }
        out.sort_by(|a, b| a.config.id.cmp(&b.config.id));
        Ok(out)
    }

    /// 更新并原子保存 `bot.json` 配置。
    ///
    /// 参数:
    /// - `config`: 更新后的配置（自动刷新 `updated_at`）
    pub fn save_config(&self, config: &mut BotConfig) -> Result<()> {
        let dir = self.bot_dir(&config.id)?;
        check_path(&dir, true)?;
        // 【个人助手】【并发保存】在同一把锁内复核版本，避免权限切换与自我修改相互覆盖
        let _lock = lock_profile(&dir, ".config.lock")?;
        ensure!(dir.is_dir(), "Bot 不存在或已归档");
        let path = dir.join("bot.json");
        if path.exists() {
            let latest: BotConfig = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
            anyhow::ensure!(
                latest.updated_at == config.updated_at && latest.id == config.id,
                "Bot 配置已变更，请重新读取后再修改"
            );
        }
        let mut next = config.clone();
        next.updated_at = Utc::now();
        write_atomic(&path, &serde_json::to_string_pretty(&next)?)?;
        *config = next;
        Ok(())
    }

    /// 更新指定 Bot 的 `SOUL.md` 文本。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    /// - `soul`: 新正文内容
    pub fn save_soul(&self, bot_id: &str, soul: &str) -> Result<()> {
        let dir = self.bot_dir(bot_id)?;
        std::fs::create_dir_all(&dir)?;
        write_atomic(&dir.join("SOUL.md"), soul)
    }

    /// 更新指定 Bot 的 `MEMORY.md`，并在覆盖前自动生成时间戳备份以支持一键 Undo。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    /// - `new_memory`: 新记忆全文
    /// - `max_backups`: 最多保留的历史备份数（超出后清理最旧快照）
    ///
    /// 返回:
    /// - 若生成了旧版备份则返回备份文件路径，首次写入返回 `None`
    pub fn update_memory_with_backup(
        &self,
        bot_id: &str,
        new_memory: &str,
        max_backups: usize,
    ) -> Result<Option<PathBuf>> {
        let dir = self.bot_dir(bot_id)?;
        let mem_path = dir.join("MEMORY.md");
        let backup_dir = dir.join(".memory-backups");
        check_path(&mem_path, false)?;
        check_path(&backup_dir, true)?;
        std::fs::create_dir_all(&backup_dir)?;

        let mut backup_written = None;
        // 1. 存在旧内容且内容发生变化时落盘时间戳快照
        if mem_path.exists() {
            let old = std::fs::read_to_string(&mem_path)?;
            if old != new_memory {
                let stamp = Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
                let backup_path = backup_dir.join(format!("MEMORY-{stamp}.md"));
                write_atomic(&backup_path, &old)?;
                backup_written = Some(backup_path);
                prune_old_backups(&backup_dir, max_backups.max(1));
            }
        }
        // 2. 原子写入新记忆内容
        write_atomic(&mem_path, new_memory)?;
        Ok(backup_written)
    }

    /// 列出指定 Bot 可用于 Undo 回滚的记忆历史快照（最新在前）。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    ///
    /// 返回:
    /// - 按时间倒序排列的备份列表
    pub fn list_memory_backups(&self, bot_id: &str) -> Result<Vec<BotMemoryBackup>> {
        let dir = self.bot_dir(bot_id)?;
        let backup_dir = dir.join(".memory-backups");
        check_path(&backup_dir, true)?;
        if !backup_dir.exists() {
            return Ok(Vec::new());
        }
        let mut backups = Vec::new();
        for entry in std::fs::read_dir(&backup_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(filename) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !filename.starts_with("MEMORY-") || !filename.ends_with(".md") {
                continue;
            }
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            backups.push(BotMemoryBackup {
                filename: filename.to_owned(),
                path,
                size_bytes,
            });
        }
        backups.sort_by(|a, b| b.filename.cmp(&a.filename));
        Ok(backups)
    }

    /// 将指定 Bot 的 `MEMORY.md` 一键回滚到最近一份备份快照，并移除已消费的该份快照。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    ///
    /// 返回:
    /// - 回滚成功返回恢复后的记忆全文；无可用备份时返回 `Ok(None)`
    pub fn undo_memory(&self, bot_id: &str) -> Result<Option<String>> {
        let backups = self.list_memory_backups(bot_id)?;
        let Some(latest) = backups.first() else {
            return Ok(None);
        };
        check_path(&latest.path, false)?;
        let restored = std::fs::read_to_string(&latest.path)?;
        let dir = self.bot_dir(bot_id)?;
        write_atomic(&dir.join("MEMORY.md"), &restored)?;
        let _ = std::fs::remove_file(&latest.path);
        Ok(Some(restored))
    }

    /// 删除指定 Bot 及其专属目录（不触碰用户工作区代码与独立密钥库）。
    ///
    /// 参数:
    /// - `bot_id`: Bot 标识
    ///
    /// 返回:
    /// - 若目录存在并已删除返回 `Ok(true)`
    pub fn delete_bot(&self, bot_id: &str) -> Result<bool> {
        let dir = self.bot_dir(bot_id)?;
        if !dir.exists() {
            return Ok(false);
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(true)
    }
}

/// 校验并规范化 Bot 标识，防止路径穿越和非法文件名字符。
///
/// 参数:
/// - `raw`: 用户输入的原始 Bot ID
///
/// 返回:
/// - 规范化后的小写 ID；为空或含非法字符时返回错误
pub fn sanitize_bot_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    anyhow::ensure!(!trimmed.is_empty(), "Bot 标识不能为空");
    anyhow::ensure!(trimmed.len() <= 48, "Bot 标识长度不能超过 48 个字符");
    anyhow::ensure!(
        trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric()),
        "Bot 标识必须以字母或数字开头"
    );
    anyhow::ensure!(
        trimmed
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_')),
        "Bot 标识仅允许小写字母、数字、连字符 `-` 与下划线 `_`"
    );
    Ok(trimmed)
}

fn default_backend() -> String {
    "builtin".to_owned()
}

fn default_true() -> bool {
    true
}

const fn default_max_concurrent_workers() -> usize {
    4
}

const fn default_max_daily_worker_spawns() -> usize {
    40
}

fn default_soul_template(name: &str, description: &str) -> String {
    let role = if description.trim().is_empty() {
        "协助用户跟进工程任务、问题排查与例行检查。"
    } else {
        description.trim()
    };
    format!(
        "# {name}\n\n## 职责\n{role}\n\n## 边界\n- 不可逆操作（删除、推送、外发消息）须先提交审批。\n- 不在输出或记忆中保存任何明文密钥与凭据。\n"
    )
}

/// 【个人助手】【检查路径】接收受管文件或目录路径和预期类型，拒绝链接、特殊文件和越界硬链接。
pub(super) fn check_path(path: &Path, directory: bool) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        },
        "档案路径不是普通文件或目录"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(directory || meta.nlink() == 1, "档案文件不允许使用硬链接");
    }
    Ok(())
}

/// 【个人助手】【归档互斥】传入 Bot 目录和锁名，返回独占句柄，Windows 将锁放在待移动目录外。
pub(super) fn lock_profile(home: &Path, name: &str) -> Result<fs::File> {
    #[cfg(windows)]
    let path = {
        let id = home
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(|| anyhow::anyhow!("无效的 Bot 目录"))?;
        home.with_file_name(format!(".{id}{name}"))
    };
    #[cfg(not(windows))]
    let path = home.join(name);
    lock_file(&path)
}

/// 【个人助手】【档案互斥】接收锁文件路径，返回独占句柄，争用时立即退出。
pub(super) fn lock_file(path: &Path) -> Result<std::fs::File> {
    check_path(path, false)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock()
        .map_err(|_| anyhow::anyhow!("档案正在修改，请稍后重试"))?;
    Ok(file)
}

/// 【个人助手】【原子写入】接收目标和正文，使用独立临时文件替换目标，失败时清理残留。
pub(super) fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = file.write_all(content.as_bytes());
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(result?)
}

fn prune_old_backups(backup_dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(backup_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with("MEMORY-") && n.ends_with(".md"))
        })
        .collect();
    files.sort();
    if files.len() > keep {
        let drop_n = files.len() - keep;
        for old in &files[..drop_n] {
            let _ = std::fs::remove_file(old);
        }
    }
}
