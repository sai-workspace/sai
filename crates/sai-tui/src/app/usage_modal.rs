//! 【TUI 额度面板】【状态机与 SWR 缓存】管理 `/usage` 账号额度弹窗的生命周期、
//! 60 秒内存 Stale-While-Revalidate 缓存、非阻塞后台异步查询、键盘与鼠标交互。

use std::time::Duration;

use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc;

use crate::clipboard;
use crate::i18n::{is_en, t};
use crate::ui::{HoverTarget, OverlayFooterAction};
use crate::usage::{self, UsageSnapshot};

use super::App;
use super::mouse::rect_contains;

/// 内存额度缓存的新鲜有效期（未过期时再次打开 `/usage` 零延迟秒开，按 `R` 可随时强制刷新）。
pub const USAGE_CACHE_TTL: Duration = Duration::from_secs(60);

/// 后台异步额度查询回传主循环的结果事件。
#[derive(Debug)]
pub struct UsageFetchEvent {
    /// 请求代际编号，用于丢弃过期并发回包
    pub req_id: u64,
    /// 查询结果（成功返回完整快照，失败返回错误信息）
    pub result: Result<UsageSnapshot, String>,
}

/// 挂在 [`App`] 上的跨打开周期额度缓存与异步通道状态。
#[derive(Default)]
pub struct UsageCacheState {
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
#[derive(Debug, Default, Clone)]
pub struct UsageModalState {
    /// 当前内容区垂直滚动行偏移
    pub scroll: usize,
    /// 最近一帧渲染计算出的最大可滚动行数
    pub max_scroll: usize,
    /// 最近一帧内容区可视行数（用于 `PgUp`/`PgDn` 翻页步长）
    pub visible_rows: usize,
}

impl App {
    /// 处理 `/usage`（及别名 `/quota`）本地斜杠命令。
    ///
    /// 参数:
    /// - `arg`: 命令后续参数（留空打开面板；`refresh`/`-r` 强制刷新；`copy` 复制缓存摘要）
    pub(super) fn handle_usage_command(&mut self, arg: &str) {
        let trimmed = arg.trim().to_ascii_lowercase();
        match trimmed.as_str() {
            "" => self.open_usage_modal(false),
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
                        "用法：/usage [refresh|copy]",
                        "Usage: /usage [refresh|copy]",
                    ),
                    true,
                );
            }
        }
    }

    /// 打开 AGY 账号额度模态弹窗，并按 SWR 策略决定直接展示缓存或后台异步拉取。
    ///
    /// 参数:
    /// - `force_refresh`: 为 `true` 时忽略 60 秒缓存强制触发一次新查询
    pub fn open_usage_modal(&mut self, force_refresh: bool) {
        self.usage_modal = Some(UsageModalState::default());
        if force_refresh || !self.usage_cache.is_fresh() {
            self.trigger_usage_fetch(force_refresh);
        }
    }

    /// 【TUI 额度面板】【派发异步查询】在 Tokio 后台任务中非阻塞执行 `agy usage --json`（含旧版回退）。
    ///
    /// 参数:
    /// - `force`: 为 `true` 时即使已有在途任务也递增代际编号发起新请求并淘汰旧回包
    pub fn trigger_usage_fetch(&mut self, force: bool) {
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
        let program = usage::resolve_agy_program();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let result = usage::fetch_agy_usage(program).await;
                let _ = tx.send(UsageFetchEvent { req_id, result });
            });
        }
    }

    /// 判断是否正处于额度查询加载中（供主循环驱动 32ms spinner 动效并及时合入结果）。
    pub fn is_usage_loading(&self) -> bool {
        self.usage_cache.loading && self.usage_modal.is_some()
    }

    /// 当后台仍有额度查询在途但弹窗已被关闭时，提供温和的轮询唤醒间隔以便悄然落入缓存。
    pub(super) fn next_usage_timer_delay(&self) -> Option<Duration> {
        if self.usage_cache.loading && self.usage_modal.is_none() {
            Some(Duration::from_millis(120))
        } else {
            None
        }
    }

    /// 非阻塞排空后台额度查询结果通道并合入缓存，返回状态是否发生变化。
    pub(super) fn poll_usage_events(&mut self) -> bool {
        let mut drained = Vec::new();
        if let Some(rx) = &mut self.usage_cache.rx {
            while let Ok(ev) = rx.try_recv() {
                drained.push(ev);
            }
        }
        if drained.is_empty() {
            return false;
        }
        let mut changed = false;
        for ev in drained {
            if self.usage_cache.in_flight_req_id != Some(ev.req_id) {
                continue;
            }
            self.usage_cache.in_flight_req_id = None;
            self.usage_cache.loading = false;
            match ev.result {
                Ok(snapshot) => {
                    self.usage_cache.snapshot = Some(snapshot);
                    self.usage_cache.error = None;
                }
                Err(err) => {
                    self.usage_cache.error = Some(err);
                }
            }
            changed = true;
        }
        changed
    }

    /// 复制当前已缓存的额度摘要到系统剪贴板并弹出轻提示。
    pub(super) fn copy_usage_summary(&mut self) {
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
                "已复制 AGY 额度摘要到剪贴板",
                "Copied AGY quota summary to clipboard",
            ),
            false,
        );
    }

    /// 处理 `/usage` 额度弹窗的键盘交互（`R` 刷新、`C` 复制、`↑↓/PgUp/PgDn` 滚动、`Esc/q` 关闭）。
    pub(super) fn handle_usage_modal_key(&mut self, key: KeyEvent) {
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
        self.usage_cache.loading = false;
        self.usage_cache.in_flight_req_id = None;
        match result {
            Ok(snap) => {
                self.usage_cache.snapshot = Some(snap);
                self.usage_cache.error = None;
            }
            Err(err) => {
                self.usage_cache.error = Some(err);
            }
        }
    }

    /// 为 `/status` 快捷菜单返回简洁的额度概览提示文案。
    pub(super) fn status_usage_detail(&self) -> String {
        let lang = self.tool_labels;
        if let Some(snap) = &self.usage_cache.snapshot {
            let freshness = usage::format::format_freshness(snap.fetched_at.elapsed(), lang);
            let mut brief = Vec::new();
            for group in snap.groups.iter().take(2) {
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
                    format!("{} · {freshness} · Enter to view details", brief.join(" / "))
                } else {
                    format!("{} · {freshness} · 回车查看明细", brief.join(" / "))
                };
            }
        }
        t(
            lang,
            "异步查询 AGY 各模型组周额度与 5 小时余量（不阻塞界面）",
            "Inspect AGY weekly & 5-hour model group quotas asynchronously",
        )
        .to_string()
    }
}
