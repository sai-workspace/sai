//! 【TUI 补全】【非阻塞工作区文件后台索引】将 `@` 补全的大目录文件遍历彻底迁离主 UI 线程：
//! 1. 启动时与切换目录时在 `tokio::task::spawn_blocking` 中预热工作区文件索引；
//! 2. 输入 `@` 触发补全时仅读取内存缓存（支持 Stale-While-Revalidate 与加载中提示），零主线程磁盘 I/O；
//! 3. 切换目录或退出时通过 `AtomicBool` 取消令牌立即中止旧扫描，按 `(cwd, generation)` 淘汰迟到批次。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc;

use crate::completion::{CompletionMenu, scan_workspace_files_progressive};

use super::App;

/// 后台工作区文件索引线程回传给 TUI 主循环的增量/完成事件。
#[derive(Debug)]
pub enum CompletionIndexEvent {
    /// 扫描到一个渐进批次或最终完整快照
    FilesBatch {
        /// 所属工作区目录
        cwd: String,
        /// 对应本次扫描的代际编号
        generation: u64,
        /// 累计扫描到的相对文件路径列表
        files: Vec<String>,
        /// 是否为最终完成批次
        complete: bool,
    },
}

/// 挂在 [`App`] 上的非阻塞工作区文件扫描调度状态。
#[derive(Default)]
pub struct CompletionAsyncState {
    /// 指向 TUI 主循环事件接收端的发送器（单测无运行循环时为 `None`，自动回退同步模式）
    tx: Option<mpsc::UnboundedSender<CompletionIndexEvent>>,
    /// 当前在途后台扫描的取消令牌
    cancel: Option<Arc<AtomicBool>>,
    /// 当前在途扫描绑定的 `(cwd, generation)`，防止重复派发
    in_flight: Option<(String, u64)>,
}

impl CompletionAsyncState {
    /// 终止当前在途的后台扫描（如切换工作区或退出 TUI 时调用）。
    pub fn cancel_in_flight(&mut self) {
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.in_flight = None;
    }
}

impl Drop for CompletionAsyncState {
    fn drop(&mut self) {
        self.cancel_in_flight();
    }
}

impl App {
    /// 挂载 TUI 主循环的补全异步事件发送端，并立即在后台预热当前工作区文件索引。
    ///
    /// 参数:
    /// - `tx`: 指向主循环 `tokio::select!` 的无界事件发送端
    pub fn attach_completion_tx(&mut self, tx: mpsc::UnboundedSender<CompletionIndexEvent>) {
        self.completion_async.tx = Some(tx);
        self.trigger_workspace_file_scan_if_needed();
    }

    /// 主动尝试预热当前 `self.cwd` 的后台文件索引（无阻塞，若缓存有效或已在扫描中则为空操作）。
    pub fn prewarm_workspace_files(&mut self) {
        self.trigger_workspace_file_scan_if_needed();
    }

    /// 【TUI 补全】【派发后台文件扫描】在确认缓存需刷新且主循环通道可用时，于阻塞线程池执行渐进扫描。
    pub fn trigger_workspace_file_scan_if_needed(&mut self) {
        let Some(tx) = self.completion_async.tx.clone() else {
            return;
        };
        let cwd = self.cwd.clone();
        if cwd.trim().is_empty() {
            return;
        }
        if let Some((ref active_cwd, _)) = self.completion_async.in_flight {
            if active_cwd == &cwd {
                return;
            }
            // 工作区已切换，立刻中止旧目录扫描
            self.completion_async.cancel_in_flight();
        }
        if !self.completion_cache.needs_file_refresh(&cwd) {
            return;
        }

        // 1. 登记扫描代际并创建独立取消令牌
        let generation = self.completion_cache.mark_files_scanning(&cwd);
        let cancel = Arc::new(AtomicBool::new(false));
        self.completion_async.cancel = Some(Arc::clone(&cancel));
        self.completion_async.in_flight = Some((cwd.clone(), generation));

        // 2. 在 Tokio 阻塞线程池（无运行时则回退独立后台线程）执行可取消渐进遍历
        let task = move || {
            let _ = scan_workspace_files_progressive(&cwd, &cancel, |files, complete| {
                let _ = tx.send(CompletionIndexEvent::FilesBatch {
                    cwd: cwd.clone(),
                    generation,
                    files,
                    complete,
                });
            });
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(task);
        } else {
            let _ = std::thread::Builder::new()
                .name("sai-file-index".into())
                .spawn(task);
        }
    }

    /// 【TUI 补全】【合入后台索引结果】处理主循环收到的增量或最终文件批次，决定是否触发重绘。
    ///
    /// 参数:
    /// - `ev`: 后台扫描任务回传的事件
    ///
    /// 返回:
    /// - 本批次有效更新了当前目录缓存且可能影响当前界面时返回 `true`
    pub fn handle_completion_index_event(&mut self, ev: CompletionIndexEvent) -> bool {
        match ev {
            CompletionIndexEvent::FilesBatch {
                cwd,
                generation,
                files,
                complete,
            } => {
                if complete
                    && self
                        .completion_async
                        .in_flight
                        .as_ref()
                        .is_some_and(|(c, g)| c == &cwd && *g == generation)
                {
                    self.completion_async.in_flight = None;
                    self.completion_async.cancel = None;
                }
                let applied = self
                    .completion_cache
                    .apply_scanned_files(&cwd, generation, files, complete);
                applied && !self.editor.is_empty()
            }
        }
    }

    /// 计算当前光标位置应展示的统一补全菜单（`/` 命令、`#` Skills、`@` 文件）。
    /// 当已挂载后台索引通道时，`@` 补全全程零磁盘阻塞：即时返回内存缓存或加载态并异步刷新。
    ///
    /// 返回:
    /// - 触发且未被本次 `Esc` 关闭时返回 `Some(CompletionMenu)`，否则返回 `None`
    pub fn active_completion_menu(&mut self) -> Option<CompletionMenu> {
        let menu = self.build_completion_menu();
        self.sync_completion_selection(menu.as_ref());
        menu
    }

    /// 【终端补全】【生成候选】根据当前光标和输入构建菜单，无参数，未触发或已关闭时返回空值。
    fn build_completion_menu(&mut self) -> Option<CompletionMenu> {
        if self.visible_shell().is_some() {
            return None;
        }
        if self.editor.is_empty() {
            self.completion_dismissed_text = None;
            return None;
        }
        let full = self.editor.text().to_string();
        if let Some(dismissed) = &self.completion_dismissed_text {
            if dismissed == &full {
                return None;
            }
            self.completion_dismissed_text = None;
        }
        let before = self.editor.text_before_cursor().to_string();
        let cmds = crate::i18n::commands::local_commands(self.tool_labels);

        // 【终端搜索】【命令候选】只对完整的首个词做模糊补全，参数和光标行中仍由原触发器判断
        if let Some(query) = full.strip_prefix('/')
            && before.len() == full.len()
            && !query.contains(char::is_whitespace)
        {
            let mut menu = self.completion_cache.build_menu(
                &self.cwd,
                "/",
                "/",
                cmds,
                &self.available_commands,
            )?;
            super::slash_completion::filter_base_commands(&mut menu, query, self.tool_labels);
            return (!menu.items.is_empty()).then_some(menu);
        }

        // 1. 挂载了异步通道时严格走非阻塞路径，绝不在主 UI 线程遍历目录
        let mut menu = if self.completion_async.tx.is_some() {
            let (menu, needs_scan) = self.completion_cache.build_menu_nonblocking(
                &self.cwd,
                &full,
                &before,
                cmds,
                &self.available_commands,
            );
            if needs_scan {
                self.trigger_workspace_file_scan_if_needed();
            }
            menu
        } else {
            // 2. 离线同步测试环境未启动主循环时保持兼容同步构建
            self.completion_cache.build_menu(
                &self.cwd,
                &full,
                &before,
                cmds,
                &self.available_commands,
            )
        };

        // 3. 【终端搜索】【命令参数】含空格时保留原有子命令前缀规则
        if menu.is_none()
            && crate::completion::detect_trigger(&full, &before)
                .is_some_and(|tr| tr.kind == crate::completion::CompletionKind::Command)
        {
            menu = super::slash_completion::build_subcommand_menu(&full, &before, self.tool_labels);
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc;

    use super::*;
    use crate::theme::{self, ThemePreset};

    #[tokio::test]
    async fn at_completion_is_nonblocking_renders_indexing_state_and_populates_from_background() {
        let root = std::env::temp_dir().join(format!(
            "sai_tui_async_at_completion_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for i in 0..240 {
            std::fs::write(src.join(format!("mod_{i:03}.rs")), "").unwrap();
        }
        std::fs::write(src.join("target_widget.rs"), "pub fn draw() {}").unwrap();

        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, root.to_string_lossy().into_owned(), None, true, true);
        let (tx, mut rx) = mpsc::unbounded_channel::<CompletionIndexEvent>();
        // 仅挂载通道不预热，模拟刚切进巨型目录立即输入 @ 的冷启动路径
        app.completion_async.tx = Some(tx);

        // 1. 输入 @ 后主线程非阻塞返回加载态菜单，不阻塞且方向键/Tab 不崩溃
        app.editor.set_text("检查 @target");
        let loading_menu = app
            .active_completion_menu()
            .expect("冷启动 @ 应立刻返回非阻塞加载态菜单");
        assert!(loading_menu.loading);

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut screen = String::new();
        for y in 0..30 {
            let mut x = 0u16;
            while x < 100 {
                let sym = buf[(x, y)].symbol();
                screen.push_str(sym);
                let step = unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                x = x.saturating_add(step);
            }
            screen.push('\n');
        }
        assert!(
            screen.contains("索引中"),
            "索引进行中应展示非阻塞加载提示:\n{screen}"
        );

        // 索引中按方向键与 Tab 不得 panic
        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Tab] {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }

        // 2. 等待后台扫描完成批次到达主循环并合入缓存
        let mut finished = false;
        while let Some(ev) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("后台文件扫描应在超时内完成")
        {
            let is_done = matches!(ev, CompletionIndexEvent::FilesBatch { complete: true, .. });
            let _ = app.handle_completion_index_event(ev);
            if is_done {
                finished = true;
                break;
            }
        }
        assert!(finished, "应收到最终完成批次");

        // 3. 索引就绪后无需重新输入，当前 @target 立即匹配并可用 Enter 采纳
        let ready_menu = app
            .active_completion_menu()
            .expect("后台扫描完成后应展示匹配文件");
        assert!(!ready_menu.loading);
        assert_eq!(ready_menu.items[0].insert_text, "@src/target_widget.rs ");

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.editor.text(), "检查 @src/target_widget.rs ");

        let _ = std::fs::remove_dir_all(&root);
    }
}
