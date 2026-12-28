//! 【界面层】【知识管理视图通用样式与文本裁剪】提供筛选芯片样式、技能暴露档位配色与
//! 头部/尾部字符裁剪辅助函数，供主视图与拆分后的配置面板共用。

use ratatui::style::{Modifier, Style};

use crate::kernel::tools::skill_policy::SkillExposure;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::KnowledgeManagerAction;

pub(super) fn chip_style(
    active: bool,
    hover: &HoverTarget,
    action: KnowledgeManagerAction,
) -> Style {
    let p = theme::palette();
    let hovered = matches!(hover, HoverTarget::KnowledgeAction(a) if *a == action);
    if active {
        Style::new()
            .fg(p.background)
            .bg(p.accent)
            .add_modifier(Modifier::BOLD)
    } else if hovered {
        theme::accent_bold()
    } else {
        theme::dim()
    }
}

pub(super) fn exposure_style(exp: SkillExposure) -> Style {
    match exp {
        SkillExposure::Index => theme::good(),
        SkillExposure::NameOnly => theme::accent(),
        SkillExposure::JevRoute => theme::warn(),
        SkillExposure::Hidden => theme::dim(),
    }
}

pub(super) fn clip_head(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

pub(super) fn clip_tail(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let skip = count.saturating_sub(max_chars.saturating_sub(1));
        let tail: String = s.chars().skip(skip).collect();
        format!("…{tail}")
    }
}
