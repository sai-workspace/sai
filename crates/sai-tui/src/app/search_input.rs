//! 【终端搜索】【粘贴路由】将搜索框粘贴与对话输入隔离，保留多个关键词之间的空白。

use super::App;

impl App {
    /// 【终端搜索】【粘贴】把 text 交给正在使用的搜索框，返回本次粘贴是否已处理。
    pub(super) fn paste_search(&mut self, text: &str) -> bool {
        let append = |query: &mut String| {
            query.extend(text.chars().map(|c| if c.is_control() { ' ' } else { c }));
        };
        if let Some(picker) = &mut self.picker {
            if picker.kind.searchable() {
                append(&mut picker.query);
                picker.selected = 0;
                self.preview_selected_theme();
            }
        } else if let Some(view) = &mut self.context_inspector {
            view.push_query(text);
        } else if let Some(view) = &mut self.prompt_viewer
            && view.search_mode
        {
            append(&mut view.search_query);
            view.recompute_search_matches(true);
        } else if let Some(view) = &mut self.tree_viewer
            && view.search_mode
        {
            append(&mut view.search_query);
            view.rebuild_visible_rows(None);
        } else if let Some(mgr) = &mut self.knowledge_manager
            && mgr.search_mode
        {
            append(&mut mgr.search_query);
            mgr.reset_search_focus();
        } else {
            return false;
        }
        true
    }
}
