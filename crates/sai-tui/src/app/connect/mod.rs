//! 【供应商接入】【/connect 向导协调与异步事件回流】构造分组供应商列表、打开向导、
//! 触发本机推理服务探测并处理全部后台 `ConnectEvent` 回流。

mod actions;
pub mod catalog_overlay;
mod input;
mod input_form;
mod mouse;
mod types;

use std::collections::HashSet;
use std::path::PathBuf;

use tokio::sync::mpsc;

use crate::i18n::{UiLang, is_en, t};
use crate::kernel::config_store::{
    ConfiguredProviderSummary, list_configured_provider_models, list_configured_providers,
};
use crate::kernel::discovery::{
    DetectedLocalService, DiscoveredModel, ProtocolChoice, detect_env_key, detect_local_services,
    featured_providers, normalize_base_url, suggest_unique_provider_id,
};

use super::App;
pub use catalog_overlay::CatalogOverlayState;
pub use types::{
    ConnectEvent, ConnectModalState, ConnectPreset, ConnectRow, ConnectSection, ConnectStep,
    EditFormState, FormSlot, ProbeSuccessKind, fuzzy_match_score,
};

/// 构造第 1 步按「已配置 / 常用供应商 / 本机服务 / 其他」排布的分组行列表。
///
/// 参数:
/// - `lang`: 当前界面语言
/// - `configured`: `models.json` 已保存供应商摘要
/// - `locals`: 已探测到的本机推理服务列表
/// - `active_provider`: 当前会话正在使用的供应商 ID（用于标注 `[当前]`）
///
/// 返回:
/// - 排序后的 `ConnectRow` 切片
pub fn build_connect_rows(
    lang: UiLang,
    configured: &[ConfiguredProviderSummary],
    locals: &[DetectedLocalService],
    active_provider: Option<&str>,
) -> Vec<ConnectRow> {
    let en = is_en(lang);
    let mut rows =
        Vec::with_capacity(configured.len() + featured_providers().len() + locals.len() + 8);
    let configured_ids: HashSet<String> = configured
        .iter()
        .map(|s| s.id.to_ascii_lowercase())
        .collect();

    // 1. 已配置供应商分组（置顶方便编辑、快测与删除）
    if !configured.is_empty() {
        rows.push(ConnectRow::Section(ConnectSection::Configured));
        for saved in configured {
            let is_active =
                active_provider.is_some_and(|cur| cur.eq_ignore_ascii_case(&saved.id));
            let proto = saved
                .api
                .map(ProtocolChoice::from_wire_api)
                .unwrap_or(ProtocolChoice::Auto);
            rows.push(ConnectRow::Provider(ConnectPreset {
                label: saved.id.clone(),
                provider_id: saved.id.clone(),
                base_url: saved.base_url.clone(),
                protocol: proto,
                api_key: saved.api_key.clone(),
                detected_env: None,
                is_existing: true,
                is_local: is_local_url(&saved.base_url),
                is_active_provider: is_active,
            }));
        }
    }

    // 2. 【供应商接入】【预设去重】已配置的供应商只在首组显示，避免空标题
    let mut featured = false;
    for spec in featured_providers() {
        if configured_ids.contains(&spec.id.to_ascii_lowercase()) {
            continue;
        }
        if !featured {
            rows.push(ConnectRow::Section(ConnectSection::Featured));
            featured = true;
        }
        rows.push(ConnectRow::Provider(ConnectPreset {
            label: if en {
                spec.label_en.into()
            } else {
                spec.label_zh.into()
            },
            provider_id: spec.id.into(),
            base_url: spec.base_url.into(),
            protocol: spec.protocol,
            api_key: String::new(),
            detected_env: detect_env_key(spec.env_vars),
            is_existing: false,
            is_local: false,
            is_active_provider: active_provider
                .is_some_and(|cur| cur.eq_ignore_ascii_case(spec.id)),
        }));
    }

    // 3. 探测到的本机推理服务（无服务时不占行）
    let mut locals = locals.iter().filter(|svc| !configured_ids.contains(&svc.id.to_ascii_lowercase())).peekable();
    if locals.peek().is_some() {
        rows.push(ConnectRow::Section(ConnectSection::Local));
        for svc in locals {
            rows.push(ConnectRow::Provider(ConnectPreset {
                label: svc.label.clone(),
                provider_id: svc.id.clone(),
                base_url: svc.base_url.clone(),
                protocol: svc.protocol,
                api_key: String::new(),
                detected_env: None,
                is_existing: false,
                is_local: true,
                is_active_provider: active_provider
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&svc.id)),
            }));
        }
    }

    // 4. 其他：完整公开目录搜索与完全自定义中转站
    rows.push(ConnectRow::Section(ConnectSection::Other));
    rows.push(ConnectRow::MoreCatalog);
    rows.push(ConnectRow::Custom);
    rows
}

fn is_local_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1") || lower.contains("://localhost") || lower.contains("://[::1]")
}

fn first_selectable_row(rows: &[ConnectRow]) -> usize {
    rows.iter().position(ConnectRow::selectable).unwrap_or(0)
}

impl App {
    /// 绑定 `/connect` 异步探测事件通道（由 `main.rs` 注入）。
    pub fn configure_connect_channel(&mut self, tx: mpsc::UnboundedSender<ConnectEvent>) {
        self.connect_tx = Some(tx);
    }

    /// 判断 `/connect` 弹窗是否正在后台探测（用于主循环保持动画帧刷新）。
    pub fn is_connect_fetching(&self) -> bool {
        matches!(
            self.connect_modal.as_ref().map(|m| &m.step),
            Some(ConnectStep::Fetching { .. })
        )
    }

    /// 解析当前 `/connect` 读写使用的 `models.json` 路径（单元测试隔离宿主真实配置）。
    pub(super) fn connect_models_path(&self) -> Option<PathBuf> {
        if let Some(explicit) = self.primary_host.builtin_launch.models_path.clone() {
            return Some(explicit);
        }
        if cfg!(test) {
            return None;
        }
        crate::paths::kernel_models_path()
    }

    /// 读取当前环境已配置的供应商摘要列表（测试模式无显式路径时返回空列表保持确定性）。
    pub(super) fn connect_configured_providers(&self) -> Vec<ConfiguredProviderSummary> {
        match self.connect_models_path() {
            Some(path) => list_configured_providers(Some(&path)),
            None => Vec::new(),
        }
    }

    /// 返回当前会话正在使用的供应商 ID（用于在第 1 步标注 `[当前]`）。
    pub(super) fn active_model_provider_id(&self) -> Option<String> {
        let cur = self
            .config_options
            .iter()
            .find(|c| c.id == "model" || c.category == "model")
            .map(|c| c.current_value.as_str())?;
        cur.split_once('/').map(|(p, _)| p.to_string())
    }

    /// 重建第 1 步分组供应商列表并自动定位首个可选行。
    pub(super) fn build_choose_preset_step(
        &self,
        locals: &[DetectedLocalService],
        local_probing: bool,
    ) -> ConnectStep {
        let configured = self.connect_configured_providers();
        let active_prov = self.active_model_provider_id();
        let rows = build_connect_rows(
            self.tool_labels,
            &configured,
            locals,
            active_prov.as_deref(),
        );
        let selected = first_selectable_row(&rows);
        ConnectStep::ChoosePreset {
            rows,
            selected,
            filter: String::new(),
            filtering: false,
            local_probing,
            confirm_delete: None,
        }
    }

    /// 【供应商接入】【打开 /connect 向导】无参展示分组列表并异步探测本机服务；传入 URL [Key] 时直接进入表单或探测。
    pub fn open_connect_modal(&mut self, arg: &str) {
        self.picker = None;
        self.selection = None;
        self.dragging = false;

        let existing_ids: Vec<String> = self
            .connect_configured_providers()
            .into_iter()
            .map(|p| p.id)
            .collect();

        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            let mut parts = trimmed.split_whitespace();
            let raw_url = parts.next().unwrap_or("");
            let raw_key = parts.next().unwrap_or("");
            let url = normalize_base_url(raw_url);
            let prov = suggest_unique_provider_id(&url, &existing_ids);
            let mut form = EditFormState::new_custom(existing_ids, self.tool_labels);
            form.provider_id = prov;
            form.base_url = url.clone();
            form.api_key = raw_key.to_string();
            form.focus = FormSlot::ApiKey;
            self.connect_modal = Some(ConnectModalState {
                step: ConnectStep::EditForm(Box::new(form)),
                next_request_id: 1,
                local_services: Vec::new(),
                catalog_cache: None,
            });
            if !raw_key.is_empty()
                && (url.starts_with("http://") || url.starts_with("https://"))
            {
                self.trigger_connect_fetch();
            }
            return;
        }

        let can_probe_local = self.connect_tx.is_some() && !cfg!(test);
        let step = self.build_choose_preset_step(&[], can_probe_local);
        self.connect_modal = Some(ConnectModalState {
            step,
            next_request_id: 2,
            local_services: Vec::new(),
            catalog_cache: None,
        });

        // 后台并发探测本机运行中的推理服务，零阻塞首帧渲染
        if can_probe_local && let Some(tx) = self.connect_tx.clone() {
            tokio::spawn(async move {
                let services = detect_local_services().await;
                let _ = tx.send(ConnectEvent::LocalDetected { services });
            });
        }
    }

    /// 处理后台异步探测/目录加载返回的 `ConnectEvent`。
    pub fn handle_connect_event(&mut self, ev: ConnectEvent) {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let models_path = self.connect_models_path();
        match ev {
            ConnectEvent::ModelsRefreshed { key, models } => self.apply_model_refresh(key, models),
            ConnectEvent::LocalDetected { services } => {
                let configured_now = self.connect_configured_providers();
                let active_prov = self.active_model_provider_id();
                let Some(modal) = &mut self.connect_modal else { return };
                modal.local_services = services;
                let visible = modal.filtered_preset_row_indices();
                if let ConnectStep::ChoosePreset {
                    rows,
                    selected,
                    local_probing,
                    ..
                } = &mut modal.step
                {
                    *local_probing = false;
                    let updated = build_connect_rows(
                        lang,
                        &configured_now,
                        &modal.local_services,
                        active_prov.as_deref(),
                    );
                    // 【供应商接入】【恢复焦点】重建前后分别按筛选索引查找，避免本机探测改变选中项
                    let previous = std::mem::replace(rows, updated);
                    let active = visible.get(*selected).and_then(|&i| previous.get(i));
                    let visible = modal.filtered_preset_row_indices();
                    if let ConnectStep::ChoosePreset { rows, selected, .. } = &mut modal.step {
                        *selected = visible.iter().position(|&i| active.is_some_and(|r| r.same_entry(&rows[i])))
                            .or_else(|| visible.iter().position(|&i| rows[i].selectable()))
                            .unwrap_or(0);
                    }
                }
            }
            ConnectEvent::CatalogLoaded { entries } => {
                let Some(modal) = &mut self.connect_modal else { return };
                modal.catalog_cache = Some(entries.clone());
                if let ConnectStep::CatalogOverlay(overlay) = &mut modal.step {
                    overlay.set_entries(entries);
                }
            }
            ConnectEvent::Fetched { request_id, result } => {
                let Some(modal) = &mut self.connect_modal else { return };
                let ConnectStep::Fetching {
                    request_id: cur_id,
                    mut form,
                    ..
                } = modal.step.clone()
                else {
                    return;
                };
                if cur_id != request_id {
                    return;
                }
                match result {
                    Ok(mut found) => {
                        self.model_directory.remember_connected(&found, &form.api_key);
                        let total = found.models.len();
                        if form.is_existing {
                            apply_existing_model_selection(
                                models_path.as_deref(),
                                &found.provider_id,
                                &mut found.models,
                            );
                        }
                        modal.step = ConnectStep::SelectModels {
                            origin_form: Some(form.clone()),
                            provider_id: found.provider_id,
                            base_url: found.base_url,
                            api: found.api,
                            api_key: form.api_key,
                            models: found.models,
                            default_model_id: None,
                            selected_row: 0,
                            filter: String::new(),
                            filtering: false,
                            probe_kind: ProbeSuccessKind::Listed { total },
                        };
                    }
                    Err(failure) => {
                        form.probe_failed = true;
                        if failure.need_model {
                            form.needs_model = true;
                            form.focus = FormSlot::ModelId;
                            form.warning = Some(
                                t(
                                    lang,
                                    "填写模型 ID 后按 Enter 验证",
                                    "Enter a model ID and press Enter to test",
                                )
                                .into(),
                            );
                            form.error = Some(failure.display_line(en));
                        } else {
                            form.warning = None;
                            form.error = Some(failure.display_line(en));
                            form.focus = if form.concise && form.is_local {
                                FormSlot::ActionTest
                            } else {
                                FormSlot::ApiKey
                            };
                        }
                        form.clamp_focus();
                        modal.step = ConnectStep::EditForm(form);
                    }
                }
            }
            ConnectEvent::SingleProbed { request_id, result } => {
                let Some(modal) = &mut self.connect_modal else { return };
                let ConnectStep::Fetching {
                    request_id: cur_id,
                    mut form,
                    ..
                } = modal.step.clone()
                else {
                    return;
                };
                if cur_id != request_id {
                    return;
                }
                match result {
                    Ok(ok) => {
                        let model_id = ok.model.id.clone();
                        modal.step = ConnectStep::SelectModels {
                            origin_form: Some(form.clone()),
                            provider_id: ok.provider_id,
                            base_url: ok.base_url,
                            api: ok.api,
                            api_key: form.api_key,
                            models: vec![ok.model],
                            default_model_id: Some(model_id),
                            selected_row: 0,
                            filter: String::new(),
                            filtering: false,
                            probe_kind: ProbeSuccessKind::SingleRequest {
                                latency_ms: ok.latency_ms,
                            },
                        };
                    }
                    Err(failure) => {
                        form.probe_failed = true;
                        form.needs_model = true;
                        form.warning = None;
                        form.error = Some(failure.display_line(en));
                        form.focus = FormSlot::ActionSaveAnyway;
                        form.clamp_focus();
                        modal.step = ConnectStep::EditForm(form);
                    }
                }
            }
            ConnectEvent::ManualEnriched {
                request_id,
                provider_id,
                base_url,
                api,
                model,
                saved_anyway,
            } => {
                let Some(modal) = &mut self.connect_modal else { return };
                let ConnectStep::Fetching {
                    request_id: cur_id,
                    form,
                    ..
                } = modal.step.clone()
                else {
                    return;
                };
                if cur_id != request_id {
                    return;
                }
                let model_id = model.id.clone();
                modal.step = ConnectStep::SelectModels {
                    origin_form: Some(form.clone()),
                    provider_id,
                    base_url,
                    api,
                    api_key: form.api_key,
                    models: vec![model],
                    default_model_id: Some(model_id),
                    selected_row: 0,
                    filter: String::new(),
                    filtering: false,
                    probe_kind: if saved_anyway {
                        ProbeSuccessKind::SavedAnyway
                    } else {
                        ProbeSuccessKind::Listed { total: 1 }
                    },
                };
            }
        }
    }
}

/// 当编辑已保存供应商并重新拉取模型列表时，将用户先前启用的模型恢复为勾选态并前置排序。
fn apply_existing_model_selection(
    models_path: Option<&std::path::Path>,
    provider_id: &str,
    models: &mut [DiscoveredModel],
) {
    let saved = list_configured_provider_models(models_path, provider_id);
    if saved.is_empty() {
        return;
    }
    let saved_set: HashSet<String> = saved.into_iter().map(|s| s.to_ascii_lowercase()).collect();
    let any_overlap = models
        .iter()
        .any(|m| saved_set.contains(&m.id.to_ascii_lowercase()));
    if !any_overlap {
        return;
    }
    for m in models.iter_mut() {
        m.selected = saved_set.contains(&m.id.to_ascii_lowercase());
    }
    models.sort_by(|a, b| {
        b.selected
            .cmp(&a.selected)
            .then_with(|| a.is_non_chat.cmp(&b.is_non_chat))
            .then_with(|| a.id.cmp(&b.id))
    });
}
