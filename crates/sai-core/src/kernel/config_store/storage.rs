//! 【共享配置】【磁盘存储】统一解析路径、校验配置、串行更新并在拆分前备份原文。

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;

use super::ModelsFile;
use super::migration::{Object, Sections};

/// 【共享配置】【定位行为配置】根据模型路径 path 返回同目录的 Agent 配置路径。
pub fn agent_config_path(path: &Path) -> PathBuf {
    sibling(path, "agent.json")
}

/// 【共享配置】【定位后端配置】根据模型路径 path 返回同目录的 ACP 配置路径。
pub fn acp_config_path(path: &Path) -> PathBuf {
    sibling(path, "acp.json")
}

/// 【共享配置】【隔离配置】根据模型路径 path 和文件名 name 返回路径，自定义文件使用独立前缀。
fn sibling(path: &Path, name: &str) -> PathBuf {
    if path.file_name().is_some_and(|n| n == "models.json") {
        path.with_file_name(name)
    } else {
        let mut file = path.file_name().unwrap_or_default().to_owned();
        file.push(".");
        file.push(name.trim_start_matches('.'));
        path.with_file_name(file)
    }
}

/// 【共享配置】【读取快照】读取 path 对应的配置组，单个文件损坏时仍加载其他可用文件。
pub fn read_models_file(path: &Path) -> Option<ModelsFile> {
    Snapshot::load(path, false).ok()?.config
}

/// 【共享配置】【严格校验】按 path 检查所有存在的配置文件，全部缺失时返回空。
pub fn load_config_checked(path: &Path) -> Result<Option<ModelsFile>> {
    Ok(Snapshot::load(path, true)?.config)
}

/// 【共享配置】【严格解析】按 path 读取配置，缺失或损坏时返回包含路径的错误。
pub fn parse_models_file_strict(path: &Path) -> Result<ModelsFile, String> {
    load_config_checked(path)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| format!("找不到配置文件 {}", path.display()))
}

/// 【共享配置】【显式迁移】拆分 path 指向的旧配置，返回原始配置备份路径，无需迁移时返回空。
pub fn migrate_config(path: &Path) -> Result<Option<PathBuf>> {
    ConfigUpdate::open(path)?.commit()
}

struct Snapshot {
    original: Sections,
    sections: Sections,
    config: Option<ModelsFile>,
    backup: Option<Vec<u8>>,
    import: bool,
}

impl Snapshot {
    /// 【共享配置】【读取磁盘】按 path 加载三份文件，strict 指定遇到错误是否中止，返回原文和有效设置。
    fn load(path: &Path, strict: bool) -> Result<Self> {
        // 1. 【共享配置】【兼容旧目录】仅在标准路径缺少模型文件时从旧目录读取，写入始终使用主目录
        let legacy =
            if !path.try_exists()? && crate::paths::kernel_models_path().as_deref() == Some(path) {
                crate::paths::legacy_kernel_models_paths()
                    .into_iter()
                    .find(|p| p.is_file())
            } else {
                None
            };
        let source = legacy.as_deref().unwrap_or(path);
        let agent_path = agent_config_path(path);
        let acp_path = acp_config_path(path);
        let (models, bytes) = read_object(source, strict)?;
        let (agent, agent_bytes) = read_object(&agent_path, strict)?;
        let (acp, acp_bytes) = read_object(&acp_path, strict)?;
        let present = bytes.is_some() || agent_bytes.is_some() || acp_bytes.is_some();

        // 2. 【共享配置】【分组解析】独立配置优先，旧字段只补全缺少的设置
        let original = Sections { models, agent, acp };
        let mut sections = original.clone();
        let mixed = checked(source, strict, || sections.split())?;
        let agent_source = if agent_bytes.is_some() {
            &agent_path
        } else {
            source
        };
        let acp_source = if acp_bytes.is_some() {
            &acp_path
        } else {
            source
        };
        let config = if present {
            Some(decode(&sections, source, agent_source, acp_source, strict)?)
        } else {
            None
        };
        Ok(Self {
            original,
            sections,
            config,
            backup: bytes.filter(|_| mixed && legacy.is_none()),
            import: legacy.is_some(),
        })
    }
}

/// 【共享配置】【读取对象】从 path 读取 JSON 对象和原始字节，strict 指定损坏时是否报错。
fn read_object(path: &Path, strict: bool) -> Result<(Object, Option<Vec<u8>>)> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound || !strict => return Ok(Default::default()),
        Err(e) => return Err(e).with_context(|| format!("读取配置文件 {} 失败", path.display())),
    };
    match serde_json::from_slice(&bytes) {
        Ok(obj) => Ok((obj, Some(bytes))),
        Err(_) if !strict => Ok(Default::default()),
        Err(e) => Err(e).with_context(|| format!("解析配置文件 {} 失败", path.display())),
    }
}

/// 【共享配置】【校验字段】解析 sections，按三个来源路径定位错误，strict 决定是否允许部分加载。
fn decode(
    sections: &Sections,
    models: &Path,
    agent: &Path,
    acp: &Path,
    strict: bool,
) -> Result<ModelsFile> {
    let mut config: ModelsFile = checked(models, strict, || {
        let file: ModelsFile = serde_json::from_value(Value::Object(sections.models.clone()))?;
        for (id, provider) in &file.providers {
            provider
                .request
                .validate()
                .map_err(|e| anyhow::anyhow!("供应商 {id} 的{}", e.1))?;
            for model in &provider.models {
                model
                    .request
                    .validate()
                    .map_err(|e| anyhow::anyhow!("模型 {id}/{} 的{}", model.id, e.1))?;
            }
        }
        Ok(file)
    })?;
    let settings: ModelsFile = checked(agent, strict, || {
        let settings: ModelsFile = serde_json::from_value(Value::Object(sections.agent_fields()))?;
        if let Some(jev) = &settings.jev {
            jev.validate()?;
        }
        if let Some(tools) = &settings.tools {
            tools.validate().map_err(anyhow::Error::msg)?;
        }
        if let Some(web) = &settings.web {
            web.validate().map_err(anyhow::Error::msg)?;
        }
        Ok(settings)
    })?;
    config.instruction_file = settings.instruction_file;
    config.base_prompt = settings.base_prompt;
    config.jev = settings.jev;
    config.tools = settings.tools;
    config.shell = settings.shell;
    config.subagent = settings.subagent;
    config.skills = settings.skills;
    config.title = settings.title;
    config.prediction = settings.prediction;
    config.memory = settings.memory;
    config.web = settings.web;
    if !sections.acp.is_empty() {
        config.acp = checked(acp, strict, || {
            ensure!(
                !sections.acp.contains_key("acp"),
                "请将后端字段直接放在 acp.json 根对象中"
            );
            let value: crate::acp::AcpConfig =
                serde_json::from_value(Value::Object(sections.acp.clone()))?;
            value.validate().map_err(anyhow::Error::msg)?;
            Ok(Some(value))
        })?;
    }
    Ok(config)
}

/// 【共享配置】【定位错误】执行 parse，严格模式返回含 path 的错误，普通读取时回退本组默认值。
fn checked<T: Default>(path: &Path, strict: bool, parse: impl FnOnce() -> Result<T>) -> Result<T> {
    match parse() {
        Err(_) if !strict => Ok(T::default()),
        result => result.with_context(|| format!("解析配置文件 {} 失败", path.display())),
    }
}

/// 持有同组配置的进程间写锁，避免两个程序用旧快照覆盖彼此的修改。
pub struct ConfigUpdate {
    pub config: ModelsFile,
    path: PathBuf,
    snapshot: Snapshot,
    _lock: File,
}

impl ConfigUpdate {
    /// 【共享配置】【开始更新】锁定 path 对应的配置组并严格校验，返回可编辑快照。
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录 {} 失败", parent.display()))?;
        }
        let lock = private_options()
            .create(true)
            .truncate(false)
            .open(sibling(path, ".config.lock"))?;
        lock.lock().context("锁定共享配置失败")?;
        let snapshot = Snapshot::load(path, true)?;
        Ok(Self {
            config: snapshot.config.clone().unwrap_or_default(),
            path: path.to_owned(),
            snapshot,
            _lock: lock,
        })
    }

    /// 【共享配置】【保存更新】提交当前快照并释放写锁，失败时返回明确原因。
    pub fn save(self) -> Result<()> {
        self.commit().map(|_| ())
    }

    /// 【共享配置】【提交更新】校验变更后先写入独立文件，最后移除模型文件中的旧字段，返回备份路径。
    fn commit(mut self) -> Result<Option<PathBuf>> {
        let path = &self.path;
        let agent = agent_config_path(path);
        let acp = acp_config_path(path);
        let snap = &mut self.snapshot;
        let before = Sections::from_config(snap.config.get_or_insert_default())?;
        let after = Sections::from_config(&self.config)?;
        let next = &mut snap.sections;
        next.apply(&before, &after);
        decode(next, path, &agent, &acp, true)?;

        // 1. 【共享配置】【备份原文】迁移前完整保存原始字节，禁止覆盖已有备份
        let backup = if let Some(bytes) = &snap.backup {
            let dest = sibling(
                path,
                &format!(
                    "models.json.before-split-{:016x}.bak",
                    rand::random::<u64>()
                ),
            );
            write_new(&dest, bytes)
                .with_context(|| format!("备份配置文件 {} 失败", path.display()))?;
            Some(dest)
        } else {
            None
        };

        // 2. 【共享配置】【按需写入】已拆分的文件只更新实际发生变化的部分
        if next.agent != snap.original.agent {
            write_object(&agent, &next.agent)?;
        }
        if next.acp != snap.original.acp {
            write_object(&acp, &next.acp)?;
        }
        if snap.import || next.models != snap.original.models {
            write_object(path, &next.models)?;
        }
        Ok(backup)
    }
}

/// 【共享配置】【文件权限】返回仅允许当前用户读写新文件的打开选项。
fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// 【共享配置】【独占创建】把 bytes 写入新建的 path 并刷盘，失败时移除未完成的文件。
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = private_options().create_new(true).open(path)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

/// 【共享配置】【原子替换】将 obj 格式化后通过同目录临时文件替换 path，返回写入结果。
fn write_object(path: &Path, obj: &Object) -> Result<()> {
    // 【共享配置】【保留软链接】配置由外部目录管理时只替换实际文件
    let target = if path.is_symlink() {
        fs::canonicalize(path).with_context(|| format!("解析配置链接 {} 失败", path.display()))?
    } else {
        path.to_owned()
    };
    let temp = target.with_file_name(format!(".sai-{:016x}.tmp", rand::random::<u64>()));
    let mut bytes = serde_json::to_vec_pretty(obj)?;
    bytes.push(b'\n');
    write_new(&temp, &bytes).with_context(|| format!("写入配置文件 {} 失败", path.display()))?;
    if let Err(e) = fs::rename(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(anyhow!("替换配置文件 {} 失败: {e}", path.display()));
    }
    Ok(())
}
