//! 【后端偏好】【独立存储】按后端标识保存终端中明确选择的模型、模式和思考等级。

use std::collections::BTreeMap;
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::acp::{AcpCommand, ResolvedAcpSpec, normalize_backend_key};

use super::{App, UserPrefs, pref_store};

#[derive(Clone, Default, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub(crate) struct BackendPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<String>,
}

type Profiles = BTreeMap<String, BackendPrefs>;

/// 【后端偏好】【定位文件】返回终端后端偏好的独立路径，单元测试不访问用户目录。
fn prefs_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    crate::paths::prefs_path().map(|path| path.with_file_name("backend-prefs.json"))
}

/// 【后端偏好】【解析标识】根据输入 spec 与解析结果 resolved 返回稳定键，避免将完整命令行写入配置。
pub(crate) fn backend_key(spec: &str, resolved: &ResolvedAcpSpec) -> String {
    let key = normalize_backend_key(spec);
    if resolved.is_builtin {
        "builtin".into()
    } else if key.eq_ignore_ascii_case(&resolved.label) && !key.contains(char::is_whitespace) {
        key
    } else {
        format!("command-{:x}", md5::compute(resolved.raw_cmd.as_bytes()))
    }
}

/// 【后端偏好】【读取设置】解析 path 中的全部偏好，仅在文件不存在时返回空表。
fn read_profiles(path: &Path) -> Result<Profiles> {
    pref_store::read(path)
}

impl BackendPrefs {
    /// 【后端偏好】【加载选择】返回 key 对应设置，旧版全局模式和思考等级仅兼容内置内核。
    pub(crate) fn load(key: &str, global: &UserPrefs) -> Self {
        let mut selected = prefs_path()
            .and_then(|p| read_profiles(&p).ok())
            .and_then(|mut profiles| profiles.remove(key))
            .unwrap_or_default();
        if key == "builtin" {
            selected.model = None;
            selected.execution_mode = selected
                .execution_mode
                .or_else(|| global.execution_mode.clone());
            selected.thought_level = selected
                .thought_level
                .or_else(|| global.thought_level.clone());
        }
        selected
    }
}

/// 【后端偏好】【增量保存】锁定 path 后重新读取，只对 key 对应的字段执行 edit，返回写入结果。
fn update_profile(path: &Path, key: &str, edit: impl FnOnce(&mut BackendPrefs)) -> Result<()> {
    pref_store::update(path, |profiles: &mut Profiles| {
        let selected = profiles.entry(key.into()).or_default();
        let before = selected.clone();
        edit(selected);
        *selected != before
    })?;
    Ok(())
}

impl App {
    /// 【终端退出】【外部恢复】仅为已登记的后端返回安全别名，避免把自定义命令或参数写入终端历史。
    pub(crate) fn resume_backend_alias(&self) -> Option<&str> {
        let key = self.backend_key.as_str();
        if !crate::paths::is_safe_session_id(key)
            || key.starts_with('-')
            || key.starts_with("command-")
        {
            return None;
        }
        (crate::acp::is_builtin_preset_id(key)
            || crate::kernel::config_store::load_acp_config(None)
                .find_entry(key)
                .is_some())
        .then_some(key)
    }

    /// 【后端偏好】【绑定主后端】切换到 key，使用 prefs 替换全部偏好并重置自动恢复记录。
    pub(crate) fn bind_backend_prefs(&mut self, key: String, prefs: BackendPrefs) {
        self.backend_key = key;
        self.primary_model_label = None;
        self.preserve_session_config = false;
        self.preferred_model = prefs.model;
        self.preferred_thought_level = prefs.thought_level;
        self.preferred_mode = prefs.execution_mode;
        self.last_auto_applied_mode = None;
        self.last_auto_applied_thought = None;
        self.restore_model = false;
    }

    /// 【后端偏好】【记录选择】只为主后端执行 edit，不将 Worker 的临时选项写入主后端配置。
    pub(super) fn remember_backend_choice(&mut self, edit: impl FnOnce(&mut BackendPrefs)) {
        if self.active_backend_id == 0
            && let Some(path) = prefs_path()
            && let Err(error) = update_profile(&path, &self.backend_key, edit)
        {
            self.toast(format!("保存后端偏好失败：{error}"), true);
        }
    }

    /// 【后端偏好】【恢复新会话】仅下发目标后端明确支持的选项，切换模型后等待新思考档位。
    pub(super) fn restore_backend_choices(&mut self) {
        if self.active_backend_id != 0 || self.connecting || self.preserve_session_config {
            return;
        }
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if self.restore_model
            && let Some(model) = &self.preferred_model
            && let Some(opt) = self
                .config_options
                .iter()
                .find(|opt| opt.id == "model" || opt.category == "model")
            && !opt.options.is_empty()
        {
            self.restore_model = false;
            if opt.current_value != *model
                && opt.options.iter().any(|choice| choice.value == *model)
                && let Some(client) = &self.client
            {
                client.send(AcpCommand::SetConfigOption {
                    session_id: sid,
                    config_id: opt.id.clone(),
                    value: model.clone(),
                });
                return;
            }
        }
        if self.pending_model_config_followup.is_none() {
            self.apply_preferred_thought_level_if_needed();
        }
        self.apply_preferred_mode_if_needed();
    }
}

#[cfg(test)]
#[path = "backend_prefs_tests.rs"]
mod tests;
