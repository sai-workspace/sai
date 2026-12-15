//! 【供应商接入】【更多供应商全目录搜索浮层】借鉴 `miyu` 的「更多供应商…」交互设计：
//! 打开即处于实时模糊搜索态，先以内置离线目录秒开，再异步融合 `models.dev` 全目录，
//! 支持搜索时使用方向键或 Ctrl+J/K/N/P 移动选行，回车直入简洁连接表单。

use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::kernel::discovery::{
    CatalogProviderEntry, detect_env_key, offline_provider_catalog,
};

use super::{ConnectPreset, fuzzy_match_score};

/// 「更多供应商…」全目录搜索子页面状态。
#[derive(Debug, Clone)]
pub struct CatalogOverlayState {
    pub entries: Vec<CatalogProviderEntry>,
    pub loading_remote: bool,
    pub query: String,
    pub selected: usize,
    pub configured_ids: HashSet<String>,
}

/// 全目录浮层处理单次按键后的路由结果。
#[derive(Debug, Clone)]
pub enum CatalogKeyOutcome {
    Stay,
    Close,
    Picked(ConnectPreset),
}

impl CatalogOverlayState {
    /// 打开全目录搜索浮层（已有缓存直接展示，否则先展示离线基线并标记远端加载中）。
    ///
    /// 参数:
    /// - `cached`: 已拉取缓存的完整目录，为空时使用离线基线
    /// - `configured_ids`: 已配置供应商 ID 集合（小写）
    ///
    /// 返回:
    /// - 初始化后的 [`CatalogOverlayState`]
    pub fn open(
        cached: Option<Vec<CatalogProviderEntry>>,
        configured_ids: HashSet<String>,
    ) -> Self {
        let (mut entries, loading_remote) = match cached {
            Some(list) => (list, false),
            None => (offline_provider_catalog(), true),
        };
        entries.retain(|entry| !configured_ids.contains(&entry.id.to_ascii_lowercase()));
        Self {
            entries,
            loading_remote,
            query: String::new(),
            selected: 0,
            configured_ids,
        }
    }

    /// 远端 `models.dev` 全目录到达后热替换列表并保持当前高亮有效。
    pub fn set_entries(&mut self, mut entries: Vec<CatalogProviderEntry>) {
        entries.retain(|entry| !self.configured_ids.contains(&entry.id.to_ascii_lowercase()));
        self.entries = entries;
        self.loading_remote = false;
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    /// 返回按模糊匹配相关性排序的候选目录原始下标列表。
    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.query.trim();
        if q.is_empty() {
            return (0..self.entries.len()).collect();
        }
        let mut scored: Vec<(usize, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                let best = fuzzy_match_score(q, &e.name)
                    .into_iter()
                    .chain(fuzzy_match_score(q, &e.id))
                    .chain(fuzzy_match_score(q, &e.base_url))
                    .max()?;
                Some((best, idx))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }

    /// 处理全目录搜索浮层的键盘事件（直接打字即筛选，支持方向键与 Ctrl+J/K/N/P 移动）。
    pub fn handle_key(&mut self, key: KeyEvent) -> CatalogKeyOutcome {
        let filtered = self.filtered_indices();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.selected = 0;
                    CatalogKeyOutcome::Stay
                } else {
                    CatalogKeyOutcome::Close
                }
            }
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.move_up(filtered.len());
                CatalogKeyOutcome::Stay
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.move_up(filtered.len());
                CatalogKeyOutcome::Stay
            }
            KeyCode::Down | KeyCode::Tab => {
                self.move_down(filtered.len());
                CatalogKeyOutcome::Stay
            }
            KeyCode::Char('k' | 'K' | 'p' | 'P') if ctrl => {
                self.move_up(filtered.len());
                CatalogKeyOutcome::Stay
            }
            KeyCode::Char('j' | 'J' | 'n' | 'N') if ctrl => {
                self.move_down(filtered.len());
                CatalogKeyOutcome::Stay
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(8);
                CatalogKeyOutcome::Stay
            }
            KeyCode::PageDown => {
                if !filtered.is_empty() {
                    self.selected = (self.selected + 8).min(filtered.len() - 1);
                }
                CatalogKeyOutcome::Stay
            }
            KeyCode::Char('u' | 'U') if ctrl => {
                self.query.clear();
                self.selected = 0;
                CatalogKeyOutcome::Stay
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                CatalogKeyOutcome::Stay
            }
            KeyCode::Enter => match self.pick_at(self.selected) {
                Some(preset) => CatalogKeyOutcome::Picked(preset),
                None => CatalogKeyOutcome::Stay,
            },
            KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.query.push(ch);
                self.selected = 0;
                CatalogKeyOutcome::Stay
            }
            _ => CatalogKeyOutcome::Stay,
        }
    }

    /// 向上移动光标（首行回绕至末行）。
    pub fn move_up(&mut self, len: usize) {
        if len > 0 {
            self.selected = if self.selected == 0 {
                len - 1
            } else {
                self.selected - 1
            };
        }
    }

    /// 向下移动光标（末行回绕至首行）。
    pub fn move_down(&mut self, len: usize) {
        if len > 0 {
            self.selected = (self.selected + 1) % len;
        }
    }

    /// 将当前过滤列表第 `filtered_row` 项转换为可进入简洁表单的 `ConnectPreset`。
    pub fn pick_at(&self, filtered_row: usize) -> Option<ConnectPreset> {
        let filtered = self.filtered_indices();
        let &entry_idx = filtered.get(filtered_row)?;
        let entry = self.entries.get(entry_idx)?;
        let detected_env = entry
            .env_var
            .as_deref()
            .and_then(|v| detect_env_key(&[v]));
        let is_local = entry.base_url.contains("://127.0.0.1")
            || entry.base_url.contains("://localhost");
        Some(ConnectPreset {
            label: entry.name.clone(),
            provider_id: entry.id.clone(),
            base_url: entry.base_url.clone(),
            protocol: entry.protocol,
            api_key: String::new(),
            detected_env,
            is_existing: false,
            is_local,
            is_active_provider: false,
        })
    }
}
