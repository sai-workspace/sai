//! 【供应商接入】【列表显隐】只保存供应商标识，保留连接参数、已选模型与运行中的会话。

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::{App, ConnectRow, ConnectStep, active_model_provider_id, build_connect_rows};
use crate::app::pref_store;
use crate::i18n::t;

impl App {
    /// 【供应商接入】【定位偏好】按当前模型文件返回独立的终端隐藏名单路径，自定义文件各自隔离。
    fn hidden_providers_path(&self) -> Option<PathBuf> {
        let path = self.connect_models_path()?;
        let mut name = path.file_name()?.to_owned();
        name.push(".hidden-providers.json");
        Some(path.with_file_name(name))
    }

    /// 【供应商接入】【读取名单】返回按小写 ID 排序的隐藏项，文件损坏时提示且不覆盖文件。
    pub(super) fn load_hidden_providers(&mut self) -> BTreeSet<String> {
        let Some(path) = self.hidden_providers_path() else {
            return BTreeSet::new();
        };
        match pref_store::read(&path) {
            Ok(ids) => ids,
            Err(_) => {
                self.toast(
                    t(
                        self.tool_labels,
                        "读取隐藏名单失败",
                        "Cannot read hidden providers",
                    ),
                    true,
                );
                BTreeSet::new()
            }
        }
    }

    /// 【供应商接入】【返回列表】从表单或目录返回首屏，沿用本机服务和隐藏名单，无返回值。
    pub(super) fn return_to_presets(&mut self) {
        let Some(modal) = &self.connect_modal else {
            return;
        };
        let step = self.build_choose_preset_step(&modal.local_services, false, &modal.hidden);
        if let Some(modal) = &mut self.connect_modal {
            modal.step = step;
        }
    }

    /// 【供应商接入】【切换名单】在普通列表与已隐藏列表间切换，清空跨页查询并定位首项，无返回值。
    pub(super) fn toggle_hidden_providers(&mut self) {
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let ConnectStep::ChoosePreset {
            hidden_only,
            selected,
            filtering,
            filter,
            confirm_delete: None,
            ..
        } = &mut modal.step
        else {
            return;
        };
        if !*hidden_only && modal.hidden.is_empty() {
            self.toast(
                t(
                    self.tool_labels,
                    "暂无已隐藏的供应商",
                    "No hidden providers",
                ),
                false,
            );
            return;
        }
        *hidden_only = !*hidden_only;
        *selected = 0;
        *filtering = false;
        filter.clear();
        self.refresh_preset_rows();
    }

    /// 【供应商接入】【保存显隐】按 id 和 hide 增量保存单项偏好，写入成功后更新向导，无返回值。
    pub(super) fn set_provider_hidden(&mut self, id: &str, hide: bool) {
        let id = id.trim().to_ascii_lowercase();
        let Some(path) = self.hidden_providers_path() else {
            self.toast(
                t(
                    self.tool_labels,
                    "无法定位隐藏名单",
                    "Hidden provider settings unavailable",
                ),
                true,
            );
            return;
        };
        // 1. 【供应商接入】【增量保存】以锁内的最新版本为准，避免同时打开的终端互相覆盖
        let result = pref_store::update(&path, |ids: &mut BTreeSet<String>| {
            if hide {
                ids.insert(id.clone())
            } else {
                ids.remove(&id)
            }
        });
        let Ok(hidden) = result else {
            self.toast(
                t(
                    self.tool_labels,
                    "保存隐藏名单失败，列表未修改",
                    "Cannot save hidden providers. List unchanged.",
                ),
                true,
            );
            return;
        };
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        modal.hidden = hidden;
        // 2. 【供应商接入】【更新视图】保留当前查询，恢复最后一项后自动返回普通列表
        match &mut modal.step {
            ConnectStep::CatalogOverlay(overlay) => overlay.exclude(&modal.hidden),
            ConnectStep::ChoosePreset {
                hidden_only: true, ..
            } if modal.hidden.is_empty() => {
                self.toggle_hidden_providers();
            }
            ConnectStep::ChoosePreset { .. } => self.refresh_preset_rows(),
            _ => {}
        }
    }

    /// 【供应商接入】【恢复焦点】重新生成可见分组，优先保留原项，否则停在最近可操作行，无返回值。
    pub(super) fn refresh_preset_rows(&mut self) {
        let Some(modal) = &self.connect_modal else {
            return;
        };
        let ConnectStep::ChoosePreset { hidden_only, .. } = &modal.step else {
            return;
        };
        let updated = if *hidden_only {
            modal
                .hidden
                .iter()
                .cloned()
                .map(ConnectRow::Hidden)
                .collect()
        } else {
            build_connect_rows(
                self.tool_labels,
                &self.connect_configured_providers(),
                &modal.local_services,
                active_model_provider_id(&self.config_options),
                &modal.hidden,
            )
        };
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        // 1. 【供应商接入】【记录焦点】可见位置与原始行号在搜索时不同
        let visible = modal.filtered_preset_row_indices();
        let ConnectStep::ChoosePreset { rows, selected, .. } = &mut modal.step else {
            return;
        };
        let previous = std::mem::replace(rows, updated);
        let active = visible.get(*selected).and_then(|&i| previous.get(i));
        // 2. 【供应商接入】【避开标题】原项消失时优先使用同一位置或下一项，其次选择上一项
        let visible = modal.filtered_preset_row_indices();
        if let ConnectStep::ChoosePreset { rows, selected, .. } = &mut modal.step {
            *selected = visible
                .iter()
                .position(|&i| active.is_some_and(|r| r.same_entry(&rows[i])))
                .or_else(|| {
                    visible
                        .iter()
                        .enumerate()
                        .skip(*selected)
                        .find(|&(_, &i)| rows[i].selectable())
                        .map(|(pos, _)| pos)
                })
                .or_else(|| visible.iter().rposition(|&i| rows[i].selectable()))
                .unwrap_or(0);
        }
    }
}
