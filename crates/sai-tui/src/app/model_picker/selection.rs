//! 【模型选择】【勾选范围】内置会话按本地供应商表筛选，未指定模型的连接保留自动发现。

use std::collections::HashSet;
use std::path::Path;

use crate::kernel::config_store::ModelsFile;

#[derive(Default)]
pub(super) struct Selection {
    explicit: bool,
    saved: HashSet<String>,
    discover: HashSet<String>,
}

impl Selection {
    /// 【模型选择】【读取范围】按 path 和已解析的 config 提取完整模型键，返回不含凭据的筛选条件。
    pub(super) fn from_config(path: &Path, config: &ModelsFile) -> Self {
        // 1. 【模型选择】【兼容环境变量】仅保存默认模型时可能没有供应商表，删除最后一项后则保留空表
        if config.providers.is_empty() {
            let explicit = match std::fs::read(path) {
                Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                    .map_or(true, |file| file.get("providers").is_some()),
                Err(err) => err.kind() != std::io::ErrorKind::NotFound,
            };
            return Self {
                explicit,
                ..Self::default()
            };
        }
        // 2. 【模型选择】【区分来源】完整键包含模型内部的渠道路径，不能只比较最后一段
        let mut scope = Self {
            explicit: true,
            ..Self::default()
        };
        for (id, provider) in &config.providers {
            if provider.models.is_empty() {
                scope.discover.insert(id.to_ascii_lowercase());
            } else {
                scope.saved.extend(
                    provider
                        .models
                        .iter()
                        .map(|m| format!("{id}/{}", m.id).to_ascii_lowercase()),
                );
            }
        }
        scope
    }

    /// 【模型选择】【自动发现】按供应商 provider 返回是否可补充在线或缓存目录。
    pub(super) fn discovers(&self, provider: &str) -> bool {
        !self.explicit || self.discover.contains(&provider.to_ascii_lowercase())
    }

    /// 【模型选择】【检查选项】按完整模型键 id 返回当前是否允许显示和切换。
    pub(super) fn allows(&self, id: &str) -> bool {
        !self.explicit
            || self.saved.contains(&id.to_ascii_lowercase())
            || id
                .split_once('/')
                .is_some_and(|(provider, _)| self.discovers(provider))
    }
}
