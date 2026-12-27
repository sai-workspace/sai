//! 【TUI 额度面板】【状态机与 SWR 缓存】管理 `/usage` 账号额度弹窗的生命周期、
//! 60 秒内存 Stale-While-Revalidate 缓存、非阻塞后台异步查询、键盘与鼠标交互。

use std::time::{Duration, Instant};

use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::{mpsc, watch};

use crate::acp::quota::{QuotaClient, QuotaError, QuotaStatus};
use crate::backend::BackendHandle;

use crate::clipboard;
use crate::i18n::{is_en, t};
use crate::ui::{HoverTarget, OverlayFooterAction};
use crate::usage::{self, UsageProvider, UsageSnapshot};

use super::App;
use super::mouse::rect_contains;

/// 内存额度缓存的新鲜有效期（未过期时再次打开 `/usage` 零延迟秒开，按 `R` 可随时强制刷新）。
pub const USAGE_CACHE_TTL: Duration = Duration::from_secs(60);

/// 后台异步额度查询回传主循环的结果事件。
#[derive(Debug)]
struct UsageFetchEvent {
    /// 请求代际编号，用于丢弃过期并发回包
    pub req_id: u64,
    /// 查询结果（成功返回完整快照，失败返回错误信息）
    pub result: Result<UsageSnapshot, FetchError>,
}

#[derive(Debug)]
enum FetchError {
    Agy(String),
    Codex(QuotaError),
}

/// 挂在 [`App`] 上的跨打开周期额度缓存与异步通道状态。
#[derive(Default)]
pub struct UsageCacheState {
    /// 仅在同一主后端代际及同一前台后端内复用快照和异步通道
    scope: (u64, u64),
    pub provider: UsageProvider,
    updates: Option<watch::Receiver<Option<QuotaStatus>>>,
    /// 最近一次成功获取的额度快照
    pub snapshot: Option<UsageSnapshot>,
    /// 当前是否有在途后台查询任务
    pub loading: bool,
    /// 最近一次查询失败的错误信息（存在缓存时作为顶部弱告警展示）
    pub error: Option<String>,
    /// 当前在途请求代际编号
    in_flight_req_id: Option<u64>,
    /// 递增请求序号
    next_req_id: u64,
    /// 异步结果发送端（按需懒初始化）
    tx: Option<mpsc::UnboundedSender<UsageFetchEvent>>,
    /// 异步结果接收端（在 `App::tick_timers` 中非阻塞排空）
    rx: Option<mpsc::UnboundedReceiver<UsageFetchEvent>>,
}

impl UsageCacheState {
    /// 判断当前内存缓存是否仍在 [`USAGE_CACHE_TTL`] 新鲜有效期内。
    pub fn is_fresh(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snap| snap.fetched_at.elapsed() < USAGE_CACHE_TTL)
    }

    /// 懒初始化无界通道并返回发送端克隆。
    fn ensure_tx(&mut self) -> mpsc::UnboundedSender<UsageFetchEvent> {
        if let Some(tx) = &self.tx {
            return tx.clone();
        }
        let (tx, rx) = mpsc::unbounded_channel();
        self.tx = Some(tx.clone());
        self.rx = Some(rx);
        tx
    }
}

/// `/usage` 居中模态弹窗的视图滚动状态。
#[derive(Debug, Default)]
pub struct UsageModalState {
    /// 本地统计与账号额度共用浮层、滚动和焦点管理
    pub stats: Option<Box<super::usage_stats::StatsState>>,
    /// 当前内容区垂直滚动行偏移
    pub scroll: usize,
    /// 最近一帧渲染计算出的最大可滚动行数
    pub max_scroll: usize,
    /// 最近一帧内容区可视行数（用于 `PgUp`/`PgDn` 翻页步长）
    pub visible_rows: usize,
}

impl App {
    /// 【账号额度】【定位连接】返回前台会话绑定的 ACP 额度句柄，不借用其他会话的账号。
    fn quota_client(&self) -> Option<&QuotaClient> {
        match self.active_client()? {
            BackendHandle::External(client) => Some(&client.quota),
            _ => None,
        }
    }

    /// 【账号额度】【识别来源】按握手、配置标识和启动命令识别 Codex，其他后端保持原有 AGY 入口。
    pub(super) fn usage_provider(&self) -> UsageProvider {
        if self.quota_client().is_some_and(QuotaClient::is_codex) {
            return UsageProvider::Codex;
        }
        let (label, command) = if self.active_backend_id == 0 {
            (&self.backend_key, &self.primary_host.current_spec)
        } else if let Some(info) = self.workers.backend_info.get(&self.active_backend_id) {
            (&info.0, &info.1)
        } else {
            return UsageProvider::Agy;
        };
        if usage::codex::matches_backend(label, command) {
            UsageProvider::Codex
        } else {
            UsageProvider::Agy
        }
    }

    /// 【账号额度】【隔离缓存】按当前连接重建缓存，丢弃旧通道和仍在途中的响应。
    fn sync_usage_scope(&mut self) {
        let scope = (self.primary_host.epoch, self.active_backend_id);
        let provider = self.usage_provider();
        if self.usage_cache.scope == scope && self.usage_cache.provider == provider {
            return;
        }
        self.usage_cache = UsageCacheState {
            scope,
            provider,
            ..Default::default()
        };
    }

    /// 处理 `/usage`（及别名 `/quota`）本地斜杠命令。
    ///
    /// 参数:
    /// - `arg`: 命令后续参数（留空打开面板；`refresh`/`-r` 强制刷新；`copy` 复制缓存摘要）
    pub(super) fn handle_usage_command(&mut self, arg: &str) {
        self.sync_usage_scope();
        let trimmed = arg.trim().to_ascii_lowercase();
        match trimmed.as_str() {
            "" => self.open_usage_modal(false),
            "stats" => self.open_usage_stats(),
            "refresh" | "-r" | "--refresh" | "reload" => self.open_usage_modal(true),
            "copy" => {
                if self.usage_cache.snapshot.is_some() {
                    self.copy_usage_summary();
                } else {
                    self.open_usage_modal(false);
                }
            }
            _ => {
                self.toast(
                    t(
                        self.tool_labels,
                        "用法：/usage [refresh|copy|stats]",
                        "Usage: /usage [refresh|copy|stats]",
                    ),
                    true,
                );
            }
        }
    }

    /// 打开当前后端的账号额度面板，按缓存有效期决定是否查询。
    ///
    /// 参数:
    /// - `force_refresh`: 为 `true` 时忽略 60 秒缓存强制触发一次新查询
    pub fn open_usage_modal(&mut self, force_refresh: bool) {
        self.sync_usage_scope();
        self.usage_modal = Some(UsageModalState::default());
        if force_refresh || !self.usage_cache.is_fresh() {
            self.trigger_usage_fetch(force_refresh);
        }
    }

    /// 【TUI 额度面板】【派发异步查询】通过当前 Codex ACP 连接或 AGY CLI 请求额度。
    ///
    /// 参数:
    /// - `force`: 为 `true` 时即使已有在途任务也递增代际编号发起新请求并淘汰旧回包
    pub fn trigger_usage_fetch(&mut self, force: bool) {
        self.sync_usage_scope();
        if self.usage_cache.loading && !force {
            return;
        }
        // 1. 分配新请求代际编号并置位加载态（保留旧 snapshot 供 SWR 瞬间展示）
        self.usage_cache.next_req_id = self.usage_cache.next_req_id.wrapping_add(1).max(1);
        let req_id = self.usage_cache.next_req_id;
        self.usage_cache.in_flight_req_id = Some(req_id);
        self.usage_cache.loading = true;
        self.usage_cache.error = None;

        // 2. 在当前 Tokio 运行时异步拉取；同步单测无运行时则仅维持状态，不触发外部真实进程
        let tx = self.usage_cache.ensure_tx();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let provider = self.usage_cache.provider;
        let client = self.quota_client().cloned();
        if provider == UsageProvider::Codex {
            self.usage_cache.updates = client.as_ref().map(QuotaClient::subscribe);
        }
        handle.spawn(async move {
            let result = match provider {
                UsageProvider::Codex => match client {
                    Some(client) => usage::codex::fetch(client).await.map_err(FetchError::Codex),
                    None => Err(FetchError::Codex(QuotaError::Disconnected)),
                },
                UsageProvider::Agy => usage::fetch_agy_usage(usage::resolve_agy_program())
                    .await
                    .map_err(FetchError::Agy),
            };
            let _ = tx.send(UsageFetchEvent { req_id, result });
        });
    }

    /// 判断是否正处于额度查询加载中（供主循环驱动 32ms spinner 动效并及时合入结果）。
    pub fn is_usage_loading(&self) -> bool {
        self.stats_loading() || (self.usage_cache.loading && self.showing_quota())
    }

    /// 当后台仍有额度查询在途但弹窗已被关闭时，提供温和的轮询唤醒间隔以便悄然落入缓存。
    pub(super) fn next_usage_timer_delay(&self) -> Option<Duration> {
        if self.stats_loading() {
            return Some(Duration::from_millis(50));
        }
        if self.usage_cache.loading && self.usage_modal.is_none() {
            Some(Duration::from_millis(120))
        } else if self.usage_modal.is_some() {
            Some(Duration::from_secs(1))
        } else {
            None
        }
    }

    /// 非阻塞排空后台额度查询结果通道并合入缓存，返回状态是否发生变化。
    pub(super) fn poll_usage_events(&mut self) -> bool {
        if let Some(stats) = self.usage_modal.as_mut().and_then(|m| m.stats.as_mut()) {
            return stats.loader.poll();
        }
        if (self.primary_host.epoch, self.active_backend_id) != self.usage_cache.scope {
            self.sync_usage_scope();
            return self.usage_modal.take().is_some();
        }
        // 1. 【账号额度】【识别自定义入口】握手完成后以适配器提供的身份为准
        if self.usage_cache.provider != UsageProvider::Codex
            && (self.usage_modal.is_some() || self.usage_cache.loading)
            && self.quota_client().is_some_and(QuotaClient::is_codex)
        {
            self.sync_usage_scope();
            if self.usage_modal.is_some() {
                self.trigger_usage_fetch(false);
            }
            return true;
        }

        // 2. 【账号额度】【处理断线】连接关闭后立即清除账号快照和订阅
        if self
            .usage_cache
            .updates
            .as_ref()
            .is_some_and(|rx| rx.has_changed().is_err())
        {
            self.usage_cache.updates = None;
            self.finish_usage_fetch(Err(FetchError::Codex(QuotaError::Disconnected)));
            return true;
        }
        let mut drained = Vec::new();
        if let Some(rx) = &mut self.usage_cache.rx {
            while let Ok(ev) = rx.try_recv() {
                drained.push(ev);
            }
        }
        let mut changed = false;
        for ev in drained {
            if self.usage_cache.in_flight_req_id != Some(ev.req_id) {
                continue;
            }
            self.finish_usage_fetch(ev.result);
            changed = true;
        }
        // 3. 【账号额度】【合并通知】只消费当前连接的最新快照，过期查询不得覆盖后端推送
        if let Some(updates) = &mut self.usage_cache.updates
            && updates.has_changed().unwrap_or(false)
        {
            let result = updates
                .borrow_and_update()
                .as_ref()
                .map(|status| usage::codex::snapshot(status, Instant::now()));
            if let Some(result) = result {
                self.finish_usage_fetch(result.map_err(FetchError::Codex));
                changed = true;
            }
        }
        changed
    }

    /// 【账号额度】【合并结果】按 result 更新缓存，账号失效或退出时立即移除旧快照。
    fn finish_usage_fetch(&mut self, result: Result<UsageSnapshot, FetchError>) {
        let cache = &mut self.usage_cache;
        cache.in_flight_req_id = None;
        cache.loading = false;
        match result {
            Ok(snapshot) => {
                cache.snapshot = Some(snapshot);
                cache.error = None;
            }
            Err(FetchError::Agy(err)) => cache.error = Some(err),
            Err(FetchError::Codex(err)) => {
                if matches!(
                    err,
                    QuotaError::AuthRequired
                        | QuotaError::Disconnected
                        | QuotaError::Unsupported
                        | QuotaError::Unavailable
                ) {
                    cache.snapshot = None;
                }
                cache.error = Some(usage::codex::error_message(err, self.tool_labels).into());
            }
        }
    }

    /// 复制当前已缓存的额度摘要到系统剪贴板并弹出轻提示。
    pub(super) fn copy_usage_summary(&mut self) {
        self.sync_usage_scope();
        let Some(snapshot) = &self.usage_cache.snapshot else {
            self.toast(
                t(
                    self.tool_labels,
                    "暂无可复制的额度数据，请等待查询完成",
                    "No quota snapshot to copy yet",
                ),
                true,
            );
            return;
        };
        let text = usage::format::format_clipboard_summary(snapshot, Utc::now(), self.tool_labels);
        clipboard::copy_text(&text);
        self.toast(
            t(
                self.tool_labels,
                "已复制额度摘要到剪贴板",
                "Copied quota summary to clipboard",
            ),
            false,
        );
    }

    /// 处理 `/usage` 额度弹窗的键盘交互（`R` 刷新、`C` 复制、`↑↓/PgUp/PgDn` 滚动、`Esc/q` 关闭）。
    pub(super) fn handle_usage_modal_key(&mut self, key: KeyEvent) {
        if self.handle_stats_key(key.code) {
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
                self.usage_modal = None;
            }
            KeyCode::Char('r' | 'R') => {
                self.trigger_usage_fetch(true);
            }
            KeyCode::Char('c' | 'C') => {
                self.copy_usage_summary();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(m) = &mut self.usage_modal {
                    m.scroll = m.scroll.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(m) = &mut self.usage_modal {
                    m.scroll = (m.scroll + 1).min(m.max_scroll);
                }
            }
            KeyCode::PageUp => {
                if let Some(m) = &mut self.usage_modal {
                    let step = m.visible_rows.saturating_sub(1).max(3);
                    m.scroll = m.scroll.saturating_sub(step);
                }
            }
            KeyCode::PageDown => {
                if let Some(m) = &mut self.usage_modal {
                    let step = m.visible_rows.saturating_sub(1).max(3);
                    m.scroll = (m.scroll + step).min(m.max_scroll);
                }
            }
            KeyCode::Home => {
                if let Some(m) = &mut self.usage_modal {
                    m.scroll = 0;
                }
            }
            KeyCode::End => {
                if let Some(m) = &mut self.usage_modal {
                    m.scroll = m.max_scroll;
                }
            }
            _ => {}
        }
    }

    /// 处理 `/usage` 额度弹窗的鼠标交互（悬停底栏按钮、点击刷新/复制/关闭、点外部关闭、滚轮滚动）。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 界面需要重绘时返回 `true`
    pub(super) fn handle_usage_modal_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_sel = self.selection.take().is_some();
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.usage_modal.clone();
        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(r, _)| rect_contains(*r, col, row))
            .map(|(_, a)| *a);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.hover = HoverTarget::None;
                if let Some(m) = &mut self.usage_modal {
                    m.scroll = m.scroll.saturating_sub(3);
                }
                true
            }
            MouseEventKind::ScrollDown => {
                self.hover = HoverTarget::None;
                if let Some(m) = &mut self.usage_modal {
                    m.scroll = (m.scroll + 3).min(m.max_scroll);
                }
                true
            }
            MouseEventKind::Moved => {
                let next_hover = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let changed = next_hover != self.hover;
                self.hover = next_hover;
                had_sel || changed
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hover = HoverTarget::None;
                if let Some(act) = footer_hit {
                    if self.handle_stats_action(act) {
                        return true;
                    }
                    match act {
                        OverlayFooterAction::Refresh => self.trigger_usage_fetch(true),
                        OverlayFooterAction::Copy => self.copy_usage_summary(),
                        OverlayFooterAction::Close => self.usage_modal = None,
                        _ => {}
                    }
                    return true;
                }
                // 点击弹窗外部区域关闭浮层，与所有居中模态框手感一致
                if hits.popup.width > 0 && !rect_contains(hits.popup, col, row) {
                    self.usage_modal = None;
                    return true;
                }
                had_sel
            }
            _ => had_sel,
        }
    }

    /// 供单元测试直接向内存缓存注入异步回包，校验渲染与交互而不启动外部进程。
    #[cfg(test)]
    pub(crate) fn apply_usage_result_for_test(&mut self, result: Result<UsageSnapshot, String>) {
        self.sync_usage_scope();
        self.finish_usage_fetch(result.map_err(FetchError::Agy));
    }

    /// 为 `/status` 快捷菜单返回简洁的额度概览提示文案。
    pub(super) fn status_usage_detail(&self) -> String {
        let lang = self.tool_labels;
        let provider = self.usage_provider();
        if self.usage_cache.scope == (self.primary_host.epoch, self.active_backend_id)
            && self.usage_cache.provider == provider
            && let Some(snap) = &self.usage_cache.snapshot
        {
            let freshness = usage::format::format_freshness(snap.fetched_at.elapsed(), lang);
            let mut brief = Vec::new();
            for group in snap.groups.iter().take(2) {
                if provider == UsageProvider::Codex {
                    let group_summary = group
                        .buckets
                        .iter()
                        .map(|bucket| {
                            format!(
                                "{} {}",
                                usage::format::format_window_label(bucket, lang),
                                usage::format::format_percent(bucket.remaining_fraction)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" / ");
                    if !group_summary.is_empty() {
                        brief.push(format!("{} {group_summary}", group.name));
                        break;
                    }
                    continue;
                }
                let short_name = group.name.split_whitespace().next().unwrap_or(&group.name);
                if let Some(min_b) = group.buckets.iter().min_by(|a, b| {
                    a.remaining_fraction
                        .partial_cmp(&b.remaining_fraction)
                        .unwrap_or(std::cmp::Ordering::Equal)
                }) {
                    brief.push(format!(
                        "{short_name} {}",
                        usage::format::format_percent(min_b.remaining_fraction)
                    ));
                }
            }
            if !brief.is_empty() {
                return if is_en(lang) {
                    format!(
                        "{} · {freshness} · Enter to view details",
                        brief.join(" / ")
                    )
                } else {
                    format!("{} · {freshness} · 回车查看明细", brief.join(" / "))
                };
            }
        }
        if provider == UsageProvider::Codex {
            return t(
                lang,
                "查看当前 Codex 账号的剩余额度和重置时间",
                "View remaining Codex quota and reset times",
            )
            .into();
        }
        t(
            lang,
            "异步查询 AGY 各模型组周额度与 5 小时余量（不阻塞界面）",
            "Inspect AGY weekly & 5-hour model group quotas asynchronously",
        )
        .to_string()
    }
}
