//! 【供应商接入】【异步探测、仍然保存与配置写回】执行 `/models` 拉取、单模型连通性实测、
//! 「仍然保存」兜底路径、配置写入与已配置供应商删除并触发内置内核热重载。

use std::collections::HashSet;
use std::time::Instant;

use crate::acp::AcpCommand;
use crate::i18n::{is_en, t};
use crate::kernel::config_store::{delete_provider, upsert_provider_with_requests};
use crate::kernel::discovery::{
    DiscoveredModel, build_manual_model_entry, fetch_provider_models_with_request,
    fetch_public_provider_catalog, is_valid_provider_id, normalize_base_url,
    probe_single_model_with_request, suggest_unique_provider_id,
};

use super::catalog_overlay::CatalogOverlayState;
use super::{ConnectEvent, ConnectModalState, ConnectPreset, ConnectStep, EditFormState, FormSlot};
use crate::app::{App, model_cache};

impl App {
    /// 【供应商接入】【打开全目录浮层】切入「更多供应商…」搜索页并按需异步拉取 `models.dev` 全目录。
    pub(super) fn open_connect_catalog_overlay(&mut self) {
        let configured_ids: HashSet<String> = self
            .connect_configured_providers()
            .into_iter()
            .map(|p| p.id.to_ascii_lowercase())
            .collect();
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let cached = modal.catalog_cache.clone();
        let need_fetch = cached.is_none() && self.connect_tx.is_some() && !cfg!(test);
        let mut overlay = CatalogOverlayState::open(cached, configured_ids);
        if !need_fetch {
            overlay.loading_remote = false;
        }
        modal.step = ConnectStep::CatalogOverlay(overlay);

        if need_fetch && let Some(tx) = self.connect_tx.clone() {
            tokio::spawn(async move {
                let entries = fetch_public_provider_catalog().await;
                let _ = tx.send(ConnectEvent::CatalogLoaded { entries });
            });
        }
    }

    /// 【供应商接入】【快捷刷新已配置供应商】在第 1 步按 `r` 时直接发起该供应商的 `/models` 探测。
    pub(super) fn quick_probe_preset(&mut self, preset: ConnectPreset) {
        let existing_ids: Vec<String> = self
            .connect_configured_providers()
            .into_iter()
            .map(|p| p.id)
            .collect();
        let form = EditFormState::from_preset(preset, existing_ids);
        if let Some(modal) = &mut self.connect_modal {
            modal.step = ConnectStep::EditForm(Box::new(form));
        }
        self.trigger_connect_fetch();
    }

    /// 【供应商接入】【刷新会话】通知同一内核的会话重新读取配置，include_active 决定是否包含前台，无返回值。
    pub(super) fn reload_connected_sessions(&self, include_active: bool) {
        let Some(client) = self
            .client
            .as_ref()
            .filter(|_| self.primary_host.is_builtin)
        else {
            return;
        };
        let foreground = self
            .transcript
            .session_id
            .as_ref()
            .filter(|_| include_active && self.active_backend_id == 0);
        let background = self
            .parallel_sessions
            .values()
            .filter(|slot| slot.backend_id == 0)
            .map(|slot| &slot.session_id);
        for sid in foreground.into_iter().chain(background) {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid.clone(),
                config_id: "__reload_models__".into(),
                value: String::new(),
            });
        }
    }

    /// 【供应商接入】【删除已配置供应商】从 `models.json` 删除目标供应商并刷新列表与内核目录。
    pub(super) fn execute_delete_provider(&mut self, provider_id: &str) {
        let lang = self.tool_labels;
        let Some(path) = self.connect_models_path() else {
            self.toast(
                t(
                    lang,
                    "无法解析 models.json 配置目录",
                    "Failed to resolve models.json config path",
                ),
                true,
            );
            return;
        };
        match delete_provider(&path, provider_id) {
            Ok(true) => {
                // 1. 【供应商接入】【同步删除】停止旧目录刷新，通知前后台内置会话更新选项
                self.model_directory.stop_discovery(provider_id);
                self.reload_connected_sessions(true);
                let locals = self
                    .connect_modal
                    .as_ref()
                    .map(|m| m.local_services.clone())
                    .unwrap_or_default();
                let next_step = self.build_choose_preset_step(&locals, false);
                if let Some(modal) = &mut self.connect_modal {
                    modal.step = next_step;
                }
                let msg = if is_en(lang) {
                    format!("Removed provider: {provider_id}")
                } else {
                    format!("已删除供应商：{provider_id}")
                };
                self.toast(msg, false);
            }
            Ok(false) => {
                self.toast(
                    t(
                        lang,
                        "未找到该已配置供应商",
                        "Configured provider not found",
                    ),
                    true,
                );
            }
            Err(err) => {
                let msg = if is_en(lang) {
                    format!("Failed to delete provider: {err:#}")
                } else {
                    format!("删除供应商失败：{err:#}")
                };
                self.toast(msg, true);
            }
        }
    }

    /// 校验表单关键字段（URL 合法性、供应商 ID 合法性与新增防重名），出错时自动定位问题字段。
    fn validate_form_before_probe(&self, form: &mut EditFormState) -> Option<(String, String)> {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let norm_url = normalize_base_url(&form.base_url);
        if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
            form.concise = false;
            form.error = Some(
                t(
                    lang,
                    "请输入以 http:// 或 https:// 开头的有效 Base URL",
                    "Please enter a valid Base URL starting with http:// or https://",
                )
                .into(),
            );
            form.focus = FormSlot::BaseUrl;
            return None;
        }
        let raw_id = form.provider_id.trim();
        let prov = if raw_id.is_empty() {
            suggest_unique_provider_id(&norm_url, &form.existing_ids)
        } else {
            if !is_valid_provider_id(raw_id) {
                form.concise = false;
                form.error = Some(if en {
                    format!("Invalid Provider ID `{raw_id}` (use letters, digits, '-' or '_')")
                } else {
                    format!("供应商 ID `{raw_id}` 格式不合法（请使用字母、数字、- 或 _）")
                });
                form.focus = FormSlot::ProviderId;
                return None;
            }
            if !form.is_existing
                && form
                    .existing_ids
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(raw_id))
            {
                form.concise = false;
                form.error = Some(if en {
                    format!(
                        "Provider ID `{raw_id}` already exists; pick another ID or edit it from list"
                    )
                } else {
                    format!("供应商 ID `{raw_id}` 已存在，请更换编号或在列表直接编辑它")
                });
                form.focus = FormSlot::ProviderId;
                return None;
            }
            raw_id.to_string()
        };
        form.provider_id = prov.clone();
        form.base_url = norm_url.clone();
        Some((prov, norm_url))
    }

    /// 【供应商接入】【触发连接测试与模型发现】优先调用免费 `/models`；若处于需要指定模型态且已填模型 ID，
    /// 则发一次最小单模型探测请求实测连通性与延迟。
    pub(super) fn trigger_connect_fetch(&mut self) {
        let lang = self.tool_labels;
        let Some(tx) = self.connect_tx.clone() else {
            if let Some(modal) = &mut self.connect_modal
                && let ConnectStep::EditForm(form) = &mut modal.step
            {
                form.error = Some(
                    t(
                        lang,
                        "当前运行环境未挂载异步接入通道",
                        "Async provider discovery channel is unavailable",
                    )
                    .into(),
                );
            }
            return;
        };

        let Some(mut form) = self.connect_modal.as_mut().and_then(|modal| {
            if let ConnectStep::EditForm(f) = &mut modal.step {
                Some((**f).clone())
            } else {
                None
            }
        }) else {
            return;
        };

        // 1. 校验 Base URL 与供应商 ID，若预设非本机且未填密钥则给出明确引导
        let Some((prov, norm_url)) = self.validate_form_before_probe(&mut form) else {
            if let Some(modal) = &mut self.connect_modal {
                modal.step = ConnectStep::EditForm(Box::new(form));
            }
            return;
        };
        let manual_model = form.model_id.trim().to_string();
        let use_single_probe = form.needs_model && !manual_model.is_empty();
        let request = if use_single_probe {
            form.requests.effective(&manual_model)
        } else {
            form.requests.provider.resolved()
        };
        if form.is_preset
            && !form.is_local
            && form.api_key.trim().is_empty()
            && request.headers.is_empty()
        {
            form.error = Some(
                t(
                    lang,
                    "请先填入 API Key（或 $ENV_VAR）再测试连接",
                    "Please enter an API Key (or $ENV_VAR) before testing",
                )
                .into(),
            );
            form.focus = FormSlot::ApiKey;
            if let Some(modal) = &mut self.connect_modal {
                modal.step = ConnectStep::EditForm(Box::new(form));
            }
            return;
        }

        let proto = form.protocol;
        let key = form.api_key.trim().to_string();
        form.error = None;
        form.warning = None;

        // 2. 【模型接入】【恢复缓存】仅列表请求可复用缓存，手动指定模型仍走单独验证
        let cache_dir = self.model_cache_dir();
        let models_path = self.connect_models_path();
        let cached = (!use_single_probe)
            .then(|| {
                self.model_directory
                    .cached_provider(&form, cache_dir.as_deref())
            })
            .flatten();
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let req_id = modal.next_request_id;
        modal.next_request_id = modal.next_request_id.saturating_add(1);
        let status_text = if use_single_probe {
            t(lang, "正在验证模型…", "Testing model…")
        } else {
            t(lang, "正在获取模型…", "Loading models…")
        };
        if let Some(found) = cached {
            modal.show_models(Box::new(form), found, Some(req_id), models_path.as_deref());
        } else {
            modal.step = ConnectStep::Fetching {
                request_id: req_id,
                form: Box::new(form),
                started_at: Instant::now(),
                status_text: status_text.into(),
            };
        }

        if use_single_probe {
            tokio::spawn(async move {
                let result = probe_single_model_with_request(
                    &prov,
                    &norm_url,
                    &key,
                    proto,
                    &manual_model,
                    &request,
                )
                .await;
                let _ = tx.send(ConnectEvent::SingleProbed {
                    request_id: req_id,
                    result,
                });
            });
        } else {
            tokio::spawn(async move {
                let result =
                    fetch_provider_models_with_request(&prov, &norm_url, &key, proto, &request)
                        .await;
                if let (Some(dir), Ok(found)) = (cache_dir, &result) {
                    let name = model_cache::request_key(found, &key, &request);
                    let _ = model_cache::write(&dir, &name, &found.models);
                }
                let _ = tx.send(ConnectEvent::Fetched {
                    request_id: req_id,
                    result,
                });
            });
        }
    }

    /// 【供应商接入】【仍然保存（跳过在线探测）】借鉴 `miyu` `save_anyway`：
    /// 若尚未填写模型 ID，自动展开并聚焦「模型 ID」行提示补填；填好后直接补全元信息进入保存确认。
    pub(super) fn trigger_save_anyway(&mut self) {
        let lang = self.tool_labels;
        let Some(mut form) = self.connect_modal.as_mut().and_then(|modal| {
            if let ConnectStep::EditForm(f) = &mut modal.step {
                Some((**f).clone())
            } else {
                None
            }
        }) else {
            return;
        };

        let Some((prov, norm_url)) = self.validate_form_before_probe(&mut form) else {
            if let Some(modal) = &mut self.connect_modal {
                modal.step = ConnectStep::EditForm(Box::new(form));
            }
            return;
        };

        let model_id = form.model_id.trim().to_string();
        if model_id.is_empty() {
            form.needs_model = true;
            form.error = None;
            form.warning = Some(t(lang, "请先填写模型 ID", "Enter a model ID first").into());
            form.focus = FormSlot::ModelId;
            if let Some(modal) = &mut self.connect_modal {
                modal.step = ConnectStep::EditForm(Box::new(form));
            }
            return;
        }

        let Some(tx) = self.connect_tx.clone() else {
            form.error = Some(
                t(
                    lang,
                    "当前运行环境未挂载异步接入通道",
                    "Async provider discovery channel is unavailable",
                )
                .into(),
            );
            if let Some(modal) = &mut self.connect_modal {
                modal.step = ConnectStep::EditForm(Box::new(form));
            }
            return;
        };

        let api = form.protocol.resolve(&norm_url, &prov);
        form.error = None;
        form.warning = None;
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let req_id = modal.next_request_id;
        modal.next_request_id = modal.next_request_id.saturating_add(1);
        modal.step = ConnectStep::Fetching {
            request_id: req_id,
            form: Box::new(form),
            started_at: Instant::now(),
            status_text: t(lang, "正在获取模型信息…", "Loading model details…").into(),
        };

        tokio::spawn(async move {
            let model = build_manual_model_entry(&model_id).await;
            let _ = tx.send(ConnectEvent::ManualEnriched {
                request_id: req_id,
                provider_id: prov,
                base_url: norm_url,
                api,
                model,
                saved_anyway: true,
            });
        });
    }

    /// 【供应商接入】【保存并热重载】将勾选模型写入 `models.json` 并激活内置内核目标模型。
    pub(super) fn confirm_connect_save(&mut self) {
        let filtered = self
            .connect_modal
            .as_ref()
            .map(ConnectModalState::filtered_model_indices)
            .unwrap_or_default();
        let Some(modal) = self.connect_modal.take() else {
            return;
        };
        let ConnectStep::SelectModels {
            provider_id,
            base_url,
            api,
            api_key,
            models,
            origin_form,
            default_model_id: pinned_default,
            selected_row,
            ..
        } = modal.step
        else {
            return;
        };

        // 1. 收集勾选模型；未勾选时自动选中当前高亮行
        let highlighted = filtered
            .get(selected_row)
            .and_then(|&idx| models.get(idx))
            .cloned();
        let mut chosen: Vec<DiscoveredModel> = models.into_iter().filter(|m| m.selected).collect();
        if chosen.is_empty()
            && let Some(h) = highlighted.clone()
        {
            chosen.push(h);
        }
        if chosen.is_empty() {
            self.toast(
                t(
                    self.tool_labels,
                    "未勾选任何模型，已取消保存",
                    "No models selected; save cancelled",
                ),
                true,
            );
            return;
        }
        let default_model_id = pinned_default
            .filter(|pin| chosen.iter().any(|c| c.id == *pin))
            .or_else(|| {
                highlighted
                    .as_ref()
                    .filter(|h| chosen.iter().any(|c| c.id == h.id))
                    .map(|h| h.id.clone())
            })
            .unwrap_or_else(|| chosen[0].id.clone());

        // 2. 写入 models.json 并通知内置内核原地热重载模型列表
        let Some(models_path) = self.connect_models_path() else {
            self.toast(
                t(
                    self.tool_labels,
                    "无法解析 models.json 配置目录",
                    "Failed to resolve models.json config path",
                ),
                true,
            );
            return;
        };

        match upsert_provider_with_requests(
            &models_path,
            &provider_id,
            &base_url,
            api,
            (!api_key.trim().is_empty()).then_some(api_key),
            &chosen,
            Some(&default_model_id),
            origin_form.as_deref().map(|form| &form.requests),
        ) {
            Ok(_) => {
                self.model_directory.stop_discovery(&provider_id);
                self.reload_connected_sessions(false);
                self.apply_connected_models(&provider_id, &default_model_id, chosen.len());
            }
            Err(err) => {
                let msg = if is_en(self.tool_labels) {
                    format!("Failed to save provider config: {err:#}")
                } else {
                    format!("保存供应商配置失败：{err:#}")
                };
                self.toast(msg, true);
            }
        }
    }
}
