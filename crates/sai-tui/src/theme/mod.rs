//! 主题与配色引擎（参考 LiteMiyu `theme/` + Material Design 3 `SchemeContent` 衍生调色板）。
//!
//! 统一管理 13 套内置精选主题与 `$XDG_CONFIG_HOME/agy-tui/themes/*.json` 用户自定义主题，
//! 通过单调递增的 `revision()` 通知 Markdown 缓存自动失效。

mod custom;
mod palette;
mod presets;

#[cfg(test)]
use std::cell::RefCell;
use std::path::PathBuf;
#[cfg(not(test))]
use std::sync::{LazyLock, PoisonError, RwLock};

use ratatui::style::{Color, Modifier, Style};

pub use custom::{CustomTheme, export_theme_template, load_custom_themes_from_dir};
pub use palette::Palette;
pub use presets::ThemePreset;

use palette::{apply_transparent_mode, blend_rgb, swatch_colors};

/// 供 `/theme` 选择器与界面展示的统一主题描述项。
#[derive(Debug, Clone)]
pub struct ThemeDescriptor {
    pub id: String,
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
enum ActiveSource {
    Builtin(ThemePreset),
    Custom(String),
}

struct ThemeState {
    source: ActiveSource,
    paint_bg: bool,
    palette: Palette,
    custom_themes: Vec<CustomTheme>,
    revision: u64,
}

impl ThemeState {
    fn new_default() -> Self {
        Self {
            source: ActiveSource::Builtin(ThemePreset::MiyuLavender),
            paint_bg: true,
            palette: ThemePreset::MiyuLavender.base_palette(),
            custom_themes: Vec::new(),
            revision: 1,
        }
    }
}

#[cfg(not(test))]
static THEME: LazyLock<RwLock<ThemeState>> =
    LazyLock::new(|| RwLock::new(ThemeState::new_default()));

#[cfg(test)]
thread_local! {
    static TEST_THEME: RefCell<ThemeState> = RefCell::new(ThemeState::new_default());
}

fn with_theme_read<R>(f: impl FnOnce(&ThemeState) -> R) -> R {
    #[cfg(not(test))]
    {
        let state = THEME.read().unwrap_or_else(PoisonError::into_inner);
        f(&state)
    }
    #[cfg(test)]
    {
        TEST_THEME.with(|cell| f(&cell.borrow()))
    }
}

fn with_theme_write<R>(f: impl FnOnce(&mut ThemeState) -> R) -> R {
    #[cfg(not(test))]
    {
        let mut state = THEME.write().unwrap_or_else(PoisonError::into_inner);
        f(&mut state)
    }
    #[cfg(test)]
    {
        TEST_THEME.with(|cell| f(&mut cell.borrow_mut()))
    }
}

/// 按内置预设与铺底标志初始化全局主题（供单元测试快速设定主题状态）。
///
/// 参数:
/// - `preset`: 内置主题预设
/// - `paint_bg`: 是否绘制实体背景色
#[cfg(test)]
pub fn init(preset: ThemePreset, paint_bg: bool) {
    with_theme_write(|state| {
        state.source = ActiveSource::Builtin(preset);
        state.paint_bg = paint_bg;
        state.palette = build_preset_palette(preset, paint_bg);
        state.revision = state.revision.wrapping_add(1);
    });
}

/// 加载用户自定义主题目录并按主题 ID（支持内置 ID/别名与自定义 ID）初始化主题。
///
/// 参数:
/// - `theme_id`: 目标主题 ID 或别名
/// - `paint_bg`: 用户偏好的铺底开关
///
/// 返回:
/// - 命中对应主题返回 `true`，未命中并回退默认主题返回 `false`
pub fn init_by_id(theme_id: &str, paint_bg: bool) -> bool {
    let custom = crate::paths::themes_dir()
        .map(|dir| load_custom_themes_from_dir(&dir))
        .unwrap_or_default();
    let legacy_transparent = is_legacy_transparent_theme_id(theme_id);
    with_theme_write(|state| {
        state.custom_themes = custom;
        if legacy_transparent {
            state.source = ActiveSource::Builtin(ThemePreset::MiyuLavender);
            state.paint_bg = false;
            state.palette = build_preset_palette(ThemePreset::MiyuLavender, false);
            state.revision = state.revision.wrapping_add(1);
            return true;
        }
        if apply_source_by_id(state, theme_id, Some(paint_bg)).is_some() {
            return true;
        }
        state.source = ActiveSource::Builtin(ThemePreset::MiyuLavender);
        state.paint_bg = paint_bg;
        state.palette = build_preset_palette(ThemePreset::MiyuLavender, paint_bg);
        state.revision = state.revision.wrapping_add(1);
        false
    })
}

/// `/theme` 选择器中透明背景额外选项的稳定 ID（与普通主题 ID 隔离）。
pub const TRANSPARENT_BG_OPTION_ID: &str = "__transparent_bg__";

/// 判断配置中的旧透明主题别名是否需要兼容映射为独立透明背景开关。
pub fn is_legacy_transparent_theme_id(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "terminal" | "transparent" | "native"
    )
}

/// 判断选择器条目是否为透明背景额外选项。
pub fn is_transparent_bg_option_id(id: &str) -> bool {
    id == TRANSPARENT_BG_OPTION_ID
}

/// 仅预览铺底/透明背景开关而不改动当前主题来源（供选择器高亮透明选项时实时预览）。
pub fn preview_paint_bg(paint_bg: bool) {
    with_theme_write(|state| {
        state.paint_bg = paint_bg;
        rebuild_active_palette(state);
    });
}

/// 重新扫描用户自定义主题目录；若当前正使用自定义主题则立即热更新其调色板。
///
/// 返回:
/// - 当前已加载的自定义主题总数
pub fn reload_custom_themes() -> usize {
    let custom = crate::paths::themes_dir()
        .map(|dir| load_custom_themes_from_dir(&dir))
        .unwrap_or_default();
    let count = custom.len();
    with_theme_write(|state| {
        state.custom_themes = custom;
        rebuild_active_palette(state);
    });
    count
}

/// 按主题 ID 或别名切换主题（支持内置与自定义主题）。
///
/// 参数:
/// - `id`: 内置主题 ID/别名或自定义主题 ID
///
/// 返回:
/// - 切换成功返回新主题的展示标签，未找到返回 `None`
pub fn set_by_id(id: &str) -> Option<String> {
    with_theme_write(|state| apply_source_by_id(state, id, None))
}

/// 预览指定主题而不持久化（供 `/theme` 选择器上下切换即时预览）。
///
/// 参数:
/// - `id`: 目标主题 ID
/// - `base_paint_bg`: 进入选择器时的原始铺底开关
///
/// 返回:
/// - 是否成功切换预览
pub fn preview_by_id(id: &str, base_paint_bg: bool) -> bool {
    with_theme_write(|state| apply_source_by_id(state, id, Some(base_paint_bg)).is_some())
}

/// 取消预览时精确还原原主题与铺底开关。
///
/// 参数:
/// - `id`: 原始主题 ID
/// - `paint_bg`: 原始铺底开关
pub fn restore_state(id: &str, paint_bg: bool) {
    with_theme_write(|state| {
        if apply_source_by_id(state, id, Some(paint_bg)).is_none() {
            state.source = ActiveSource::Builtin(ThemePreset::MiyuLavender);
            state.paint_bg = paint_bg;
            rebuild_active_palette(state);
        }
    });
}

/// 切换当前主题的铺底色 / 透明背景状态。
///
/// 返回:
/// - 切换后的 `paint_bg` 状态（`true` 表示铺底色，`false` 表示透明继承终端）
pub fn toggle_bg() -> bool {
    with_theme_write(|state| {
        state.paint_bg = !state.paint_bg;
        rebuild_active_palette(state);
        state.paint_bg
    })
}

/// 将当前激活主题导出为可编辑 JSON 模板文件。
///
/// 参数:
/// - `raw_name`: 导出文件名（不含扩展名），为空时使用 `"custom"`
///
/// 返回:
/// - 成功返回写入路径并自动重载自定义主题列表，失败返回错误信息
pub fn export_current_theme(raw_name: &str) -> Result<PathBuf, String> {
    let dir = crate::paths::themes_dir().ok_or_else(|| "无法解析用户配置目录".to_string())?;
    let (base_id, base_palette) = with_theme_read(|state| match &state.source {
        ActiveSource::Builtin(p) => (p.id().to_string(), p.base_palette()),
        ActiveSource::Custom(cid) => {
            if let Some(ct) = state.custom_themes.iter().find(|t| t.id == *cid) {
                (ct.base_preset.id().to_string(), ct.palette)
            } else {
                (
                    ThemePreset::MiyuLavender.id().to_string(),
                    state.palette,
                )
            }
        }
    });
    let saved = export_theme_template(&dir, raw_name, &base_id, &base_palette)?;
    let _ = reload_custom_themes();
    Ok(saved)
}

/// 按当前界面语言返回全部可选主题列表（内置预设 + 已加载用户自定义主题）。
pub fn list_themes_styled(lang: crate::i18n::UiLang) -> Vec<ThemeDescriptor> {
    let is_en = crate::i18n::is_en(lang);
    with_theme_read(|state| {
        let mut list = Vec::with_capacity(ThemePreset::ALL.len() + state.custom_themes.len());
        for &preset in ThemePreset::ALL {
            list.push(ThemeDescriptor {
                id: preset.id().to_string(),
                label: preset.label_styled(lang).to_string(),
                detail: format!("{} · {}", preset.category_tag_styled(lang), preset.id()),
            });
        }
        for custom in &state.custom_themes {
            let mode_tag = if is_en { "Custom" } else { "自定义" };
            list.push(ThemeDescriptor {
                id: custom.id.clone(),
                label: custom.label.clone(),
                detail: format!("{mode_tag} · {}", custom.id),
            });
        }
        list
    })
}

/// 返回全部可选主题列表（全部内置预设 + 已加载的用户自定义主题）。
#[allow(dead_code)]
pub fn list_themes() -> Vec<ThemeDescriptor> {
    list_themes_styled(crate::i18n::UiLang::Zh)
}

/// 按主题 ID 查询用于选择器展示的 5 色代表色板。
///
/// 参数:
/// - `id`: 内置或自定义主题 ID
///
/// 返回:
/// - 命中时返回 `[Color; 5]`，否则返回 `None`
pub fn swatches_for_id(id: &str) -> Option<[Color; 5]> {
    if let Some(preset) = ThemePreset::parse(id) {
        return Some(swatch_colors(&preset.base_palette()));
    }
    with_theme_read(|state| {
        state
            .custom_themes
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(id))
            .map(|t| swatch_colors(&t.palette))
    })
}

/// 返回当前激活主题对应的内置预设（自定义主题时返回其基底预设）。
#[allow(dead_code)]
pub fn current_preset() -> ThemePreset {
    with_theme_read(|state| match &state.source {
        ActiveSource::Builtin(p) => *p,
        ActiveSource::Custom(cid) => state
            .custom_themes
            .iter()
            .find(|t| t.id == *cid)
            .map(|t| t.base_preset)
            .unwrap_or(ThemePreset::MiyuLavender),
    })
}

/// 返回当前激活主题的稳定 ID（用于持久化与首页展示）。
pub fn current_theme_id() -> String {
    with_theme_read(|state| match &state.source {
        ActiveSource::Builtin(p) => p.id().to_string(),
        ActiveSource::Custom(cid) => cid.clone(),
    })
}

/// 返回当前激活主题的展示名称。
#[allow(dead_code)]
pub fn current_theme_label() -> String {
    with_theme_read(|state| match &state.source {
        ActiveSource::Builtin(p) => p.label().to_string(),
        ActiveSource::Custom(cid) => state
            .custom_themes
            .iter()
            .find(|t| t.id == *cid)
            .map(|t| t.label.clone())
            .unwrap_or_else(|| cid.clone()),
    })
}

/// 返回当前是否开启实体背景铺底。
pub fn paint_bg() -> bool {
    with_theme_read(|state| state.paint_bg)
}

/// 返回当前主题单调递增修订号（每次切换主题、开关透明或重载配置均递增）。
pub fn revision() -> u64 {
    with_theme_read(|state| state.revision)
}

/// 返回当前生效的完整调色板快照。
pub fn palette() -> Palette {
    with_theme_read(|state| state.palette)
}

/// 返回多选选中行使用的整行背景色，确保与光标行底色及透明背景场景下均可辨识。
///
/// 返回:
/// - 选中行背景色；强调色不是 RGB 时回退为常规光标行底色
pub fn multi_select_bg() -> Color {
    let p = palette();
    let Color::Rgb(ar, ag, ab) = p.accent else {
        return p.row_focus_bg;
    };
    // 1. 常规主题将强调色按固定比例混入当前底色，和光标行灰蓝底色形成区分
    if let Color::Rgb(br, bg, bb) = p.background {
        return blend_rgb(Color::Rgb(br, bg, bb), Color::Rgb(ar, ag, ab), 36);
    }
    // 2. 透明背景模式没有底色，按正文亮度衍生深/浅强调底色，避免回退为 Reset 不可见
    if let Color::Rgb(tr, tg, tb) = p.text {
        if u32::from(tr) + u32::from(tg) + u32::from(tb) > 384 {
            return Color::Rgb(
                (u32::from(ar) * 38 / 100 + 12) as u8,
                (u32::from(ag) * 38 / 100 + 12) as u8,
                (u32::from(ab) * 38 / 100 + 18) as u8,
            );
        }
        return Color::Rgb(
            ((u32::from(ar) * 30 + 255 * 70) / 100) as u8,
            ((u32::from(ag) * 30 + 255 * 70) / 100) as u8,
            ((u32::from(ab) * 30 + 255 * 70) / 100) as u8,
        );
    }
    p.row_focus_bg
}

fn build_preset_palette(preset: ThemePreset, paint_bg: bool) -> Palette {
    let mut p = preset.base_palette();
    if !paint_bg {
        apply_transparent_mode(&mut p);
    }
    p
}

fn apply_source_by_id(
    state: &mut ThemeState,
    raw_id: &str,
    explicit_paint_bg: Option<bool>,
) -> Option<String> {
    let needle = raw_id.trim();
    if needle.is_empty() {
        return None;
    }
    if is_legacy_transparent_theme_id(needle) {
        state.paint_bg = false;
        rebuild_active_palette(state);
        return Some("透明背景（继承终端）".to_string());
    }

    // 1. 优先匹配精确的自定义主题 ID（避免用户显式选择自定义主题被别名截胡）
    if let Some(ct) = state
        .custom_themes
        .iter()
        .find(|t| t.id.eq_ignore_ascii_case(needle))
        .cloned()
    {
        state.source = ActiveSource::Custom(ct.id.clone());
        state.paint_bg = explicit_paint_bg.unwrap_or(state.paint_bg);
        rebuild_active_palette(state);
        return Some(ct.label);
    }

    // 2. 匹配内置主题 ID 与常用别名
    if let Some(preset) = ThemePreset::parse(needle) {
        state.source = ActiveSource::Builtin(preset);
        state.paint_bg = explicit_paint_bg.unwrap_or(state.paint_bg);
        rebuild_active_palette(state);
        return Some(preset.label().to_string());
    }

    None
}

fn rebuild_active_palette(state: &mut ThemeState) {
    let mut p = match &state.source {
        ActiveSource::Builtin(preset) => preset.base_palette(),
        ActiveSource::Custom(cid) => state
            .custom_themes
            .iter()
            .find(|t| t.id == *cid)
            .map(|t| t.palette)
            .unwrap_or_else(|| ThemePreset::MiyuLavender.base_palette()),
    };
    if !state.paint_bg {
        apply_transparent_mode(&mut p);
    }
    state.palette = p;
    state.revision = state.revision.wrapping_add(1);
}

pub fn text() -> Style {
    Style::new().fg(palette().text)
}
pub fn dim() -> Style {
    Style::new().fg(palette().dim)
}
pub fn faint() -> Style {
    Style::new().fg(palette().faint)
}
pub fn accent() -> Style {
    Style::new().fg(palette().accent)
}
pub fn accent_bold() -> Style {
    Style::new()
        .fg(palette().accent)
        .add_modifier(Modifier::BOLD)
}
pub fn picked() -> Style {
    Style::new()
        .fg(palette().picked)
        .add_modifier(Modifier::BOLD)
}
pub fn picked_bar() -> Style {
    let p = palette();
    Style::new()
        .bg(p.accent)
        .fg(p.on_accent)
        .add_modifier(Modifier::BOLD)
}
pub fn user_bar() -> Style {
    Style::new().fg(palette().accent)
}
pub fn thought() -> Style {
    Style::new().fg(palette().thought)
}
pub fn good() -> Style {
    Style::new().fg(palette().good)
}
pub fn warn() -> Style {
    Style::new().fg(palette().warn)
}
pub fn error() -> Style {
    Style::new().fg(palette().error)
}
pub fn added() -> Style {
    Style::new().fg(palette().added)
}
pub fn removed() -> Style {
    Style::new().fg(palette().removed)
}
pub fn side_title() -> Style {
    Style::new().fg(palette().side_title)
}
pub fn model() -> Style {
    Style::new().fg(palette().text).add_modifier(Modifier::BOLD)
}

// Markdown 语义样式
pub fn md_h1() -> Style {
    Style::new()
        .fg(palette().text)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}
pub fn md_heading() -> Style {
    Style::new()
        .fg(palette().md_heading)
        .add_modifier(Modifier::BOLD)
}
pub fn md_title() -> Style {
    Style::new().fg(palette().text).add_modifier(Modifier::BOLD)
}
pub fn md_bold() -> Style {
    Style::new()
        .fg(palette().md_bold)
        .add_modifier(Modifier::BOLD)
}
pub fn md_italic() -> Style {
    Style::new()
        .fg(palette().md_italic)
        .add_modifier(Modifier::ITALIC)
}
pub fn md_code() -> Style {
    Style::new().fg(palette().md_code)
}
pub fn md_link() -> Style {
    Style::new()
        .fg(palette().md_link)
        .add_modifier(Modifier::BOLD)
}
pub fn md_url() -> Style {
    Style::new().fg(palette().md_url)
}
pub fn md_image() -> Style {
    Style::new().fg(palette().md_image)
}
pub fn md_quote() -> Style {
    Style::new()
        .fg(palette().md_quote)
        .add_modifier(Modifier::ITALIC)
}
pub fn md_table_head() -> Style {
    Style::new()
        .fg(palette().md_table_head)
        .add_modifier(Modifier::BOLD)
}
pub fn md_list() -> Style {
    Style::new().fg(palette().accent)
}
pub fn md_math() -> Style {
    Style::new().fg(palette().md_math)
}

// 代码高亮语义样式
pub fn code_keyword() -> Style {
    Style::new().fg(palette().code_keyword)
}
pub fn code_function() -> Style {
    Style::new().fg(palette().code_function)
}
pub fn code_string() -> Style {
    Style::new().fg(palette().code_string)
}
pub fn code_number() -> Style {
    Style::new().fg(palette().code_number)
}
pub fn code_comment() -> Style {
    Style::new()
        .fg(palette().code_comment)
        .add_modifier(Modifier::ITALIC)
}
pub fn code_type() -> Style {
    Style::new().fg(palette().code_type)
}
pub fn code_constant() -> Style {
    Style::new().fg(palette().code_constant)
}
pub fn code_property() -> Style {
    Style::new().fg(palette().code_property)
}
pub fn code_operator() -> Style {
    Style::new().fg(palette().code_operator)
}
pub fn code_macro() -> Style {
    Style::new().fg(palette().code_macro)
}
pub fn code_parameter() -> Style {
    Style::new().fg(palette().code_parameter)
}

#[cfg(test)]
mod tests;
