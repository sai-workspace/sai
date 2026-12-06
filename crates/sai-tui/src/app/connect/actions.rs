//! 【供应商接入】【异步探测与配置保存】触发后台 `/models` 拉取、单模型手工补全
//! 以及勾选结果持久化到 `models.json` 并热重载激活。

use std::time::Instant;

use crate::kernel::config_store::upsert_provider_models;
use crate::kernel::discovery::match_score::derive_provider_id_from_url;
use crate::kernel::discovery::{
    DiscoveredModel, build_manual_model_entry, fetch_provider_models, normalize_base_url,
};

use super::{ConnectEvent, ConnectModalState, ConnectStep};
use crate::app::App;

impl App {
    /// 【供应商接入】【触发模型拉取】校验表单后发起后台异步 `/models` 请求与公开目录补全。
    pub(super) fn trigger_connect_fetch(&mut self) {
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let ConnectStep::EditForm {
            provider_id,
            protocol,
            base_url,
            api_key,
            error,
            ..
        } = &mut modal.step
        else {
            return;
        };

        // 1. 校验 Base URL 并自动推导供应商 ID
        let en = crate::i18n::is_en(self.tool_labels);
        let norm_url = normalize_base_url(base_url);
        if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
            *error = Some(if en {
                "Please enter a valid Base URL starting with http:// or https://".into()
            } else {
                "请输入以 http:// 或 https:// 开头的有效 Base URL".into()
            });
            return;
        }
        if provider_id.trim().is_empty() {
            *provider_id = derive_provider_id_from_url(&norm_url);
        }
        let prov = provider_id.trim().to_string();
        let proto = *protocol;
        let key = api_key.trim().to_string();

        // 2. 切换为拉取进度态并派发异步探测任务
        let Some(tx) = self.connect_tx.clone() else {
            *error = Some(if en {
                "Async provider discovery channel is unavailable".into()
            } else {
                "当前运行环境未挂载异步接入通道".into()
            });
            return;
        };
        let req_id = modal.next_request_id;
        modal.next_request_id = modal.next_request_id.saturating_add(1);
        modal.step = ConnectStep::Fetching {
            request_id: req_id,
            provider_id: prov.clone(),
            protocol: proto,
            base_url: norm_url.clone(),
            api_key: key.clone(),
            started_at: Instant::now(),
            status_text: if en {
                format!("Connecting to {norm_url} to fetch models and enrich metadata…")
            } else {
                format!("正在连接 {norm_url} 拉取模型并自动补全上下文与思考变体…")
            },
        };

        tokio::spawn(async move {
            let result = fetch_provider_models(&prov, &norm_url, &key, proto)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(ConnectEvent::Fetched {
                request_id: req_id,
                result,
            });
        });
    }

    /// 【供应商接入】【手工模型目录补全】当供应商关闭 `/models` 时，按指定 ID 自动补全元信息。
    pub(super) fn trigger_manual_model_enrich(&mut self) {
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let ConnectStep::EditForm {
            provider_id,
            protocol,
            base_url,
            api_key,
            manual_model_id,
            error,
            ..
        } = &mut modal.step
        else {
            return;
        };
        let en = crate::i18n::is_en(self.tool_labels);
        let model_id = manual_model_id.trim().to_string();
        if model_id.is_empty() {
            *error = Some(if en {
                "Please enter a model ID to connect".into()
            } else {
                "请输入要接入的模型 ID".into()
            });
            return;
        }
        let norm_url = normalize_base_url(base_url);
        if !norm_url.starts_with("http://") && !norm_url.starts_with("https://") {
            *error = Some(if en {
                "Base URL must start with http:// or https://".into()
            } else {
                "Base URL 必须以 http:// 或 https:// 开头".into()
            });
            return;
        }
        let prov = if provider_id.trim().is_empty() {
            derive_provider_id_from_url(&norm_url)
        } else {
            provider_id.trim().to_string()
        };
        let api = protocol.resolve(&norm_url, &prov);
        let key = api_key.trim().to_string();
        let proto = *protocol;

        let Some(tx) = self.connect_tx.clone() else {
            *error = Some(if en {
                "Async provider discovery channel is unavailable".into()
            } else {
                "当前运行环境未挂载异步接入通道".into()
            });
            return;
        };
        let req_id = modal.next_request_id;
        modal.next_request_id = modal.next_request_id.saturating_add(1);
        modal.step = ConnectStep::Fetching {
            request_id: req_id,
            provider_id: prov.clone(),
            protocol: proto,
            base_url: norm_url.clone(),
            api_key: key,
            started_at: Instant::now(),
            status_text: if en {
                format!("Enriching context & reasoning metadata for {model_id}…")
            } else {
                format!("正在为 {model_id} 自动补全上下文与思考变体…")
            },
        };

        tokio::spawn(async move {
            let model = build_manual_model_entry(&model_id).await;
            let _ = tx.send(ConnectEvent::ManualEnriched {
                request_id: req_id,
                provider_id: prov,
                base_url: norm_url,
                api,
                model,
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
        let mut chosen: Vec<DiscoveredModel> =
            models.into_iter().filter(|m| m.selected).collect();
        if chosen.is_empty()
            && let Some(h) = highlighted.clone()
        {
            chosen.push(h);
        }
        if chosen.is_empty() {
            self.toast(
                crate::i18n::t(self.tool_labels, "未勾选任何模型，已取消保存", "No models selected; save cancelled"),
                true,
            );
            return;
        }
        let default_model_id = highlighted
            .as_ref()
            .filter(|h| chosen.iter().any(|c| c.id == h.id))
            .map(|h| h.id.clone())
            .unwrap_or_else(|| chosen[0].id.clone());

        // 2. 写入 models.json 并通知内置内核原地热重载模型列表
        let Some(models_path) = self
            .primary_host
            .builtin_launch
            .models_path
            .clone()
            .or_else(crate::paths::kernel_models_path)
        else {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "无法解析 models.json 配置目录",
                    "Failed to resolve models.json config path",
                ),
                true,
            );
            return;
        };

        match upsert_provider_models(
            &models_path,
            &provider_id,
            &base_url,
            api,
            (!api_key.trim().is_empty()).then_some(api_key),
            &chosen,
            Some(&default_model_id),
        ) {
            Ok(_) => {
                self.apply_connected_models(&provider_id, &default_model_id, chosen.len());
            }
            Err(err) => {
                let msg = if crate::i18n::is_en(self.tool_labels) {
                    format!("Failed to save provider config: {err:#}")
                } else {
                    format!("保存供应商配置失败：{err:#}")
                };
                self.toast(msg, true);
            }
        }
    }
}
