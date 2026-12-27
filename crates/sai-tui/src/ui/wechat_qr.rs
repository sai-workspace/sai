//! 【微信接入】【TUI 扫码弹窗】在终端模态浮层中以高对比度 Unicode 半块矩阵渲染微信登录二维码。
//!

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::WechatLoginOverlay;
use crate::linebreak;
use crate::theme;
use crate::wechat::login::WechatLoginPhase;

/// 绘制居中的微信扫码登录模态弹窗（支持深浅色终端清晰扫码与验证码输入）。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端完整区域
/// - `overlay`: 当前微信扫码登录浮层状态
///
/// 返回:
/// - 处于验证码输入态且光标落在可见区内时返回硬件光标坐标 `(col, row)`
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    overlay: &WechatLoginOverlay,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::t;
    let p = theme::palette();
    let qr_w = overlay
        .qr_lines
        .iter()
        .map(|l| l.width())
        .max()
        .unwrap_or(32) as u16;
    let qr_h = overlay.qr_lines.len() as u16;

    // 1. 按二维码实际尺寸计算紧凑居中弹窗区域
    let need_w = (qr_w.saturating_add(6)).max(46);
    let extra_h: u16 = if overlay.phase == WechatLoginPhase::NeedVerifyCode {
        8
    } else {
        6
    };
    let need_h = qr_h.saturating_add(extra_h).max(12);
    let max_w = full.width.max(1);
    let max_h = full.height.max(1);
    let popup_w = need_w
        .min(full.width.saturating_sub(2).max(1))
        .max(24.min(max_w))
        .min(max_w);
    let popup_h = need_h
        .min(full.height.saturating_sub(2).max(1))
        .max(10.min(max_h))
        .min(max_h);
    let x = full.x + full.width.saturating_sub(popup_w) / 2;
    let y = full.y + full.height.saturating_sub(popup_h) / 2;
    let popup = Rect::new(x, y, popup_w, popup_h);

    frame.render_widget(super::ClearOverlay, popup);

    let phase_style = match overlay.phase {
        WechatLoginPhase::Failed | WechatLoginPhase::Expired => theme::error(),
        WechatLoginPhase::Scanned | WechatLoginPhase::NeedVerifyCode => theme::warn(),
        WechatLoginPhase::Loading | WechatLoginPhase::Waiting => theme::accent(),
    };
    let title = Line::from(vec![
        Span::styled(
            t(lang, " 微信扫码接入 ", " WeChat QR Login "),
            theme::accent_bold(),
        ),
        Span::styled(
            format!("· {} ", phase_badge(overlay.phase, lang)),
            phase_style,
        ),
    ]);
    let footer_hint = if overlay.phase == WechatLoginPhase::NeedVerifyCode {
        t(
            lang,
            " 输入验证码后 Enter 提交 · Esc 关闭 ",
            " Enter code then Submit · Esc Close ",
        )
    } else {
        t(
            lang,
            " R 刷新二维码 · C 复制链接 · Esc 关闭 ",
            " R Refresh QR · C Copy URL · Esc Close ",
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(phase_style)
        .title_top(title)
        .title_bottom(
            Line::from(Span::styled(footer_hint, theme::faint())).alignment(Alignment::Right),
        )
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 3 || inner.width < 12 {
        return None;
    }

    // 2. 组装二维码矩阵（强制白底黑块保证所有深浅色终端均可扫码）与状态说明
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(inner.height));
    let qr_style = Style::new().fg(Color::Black).bg(Color::White);
    let max_qr_rows = usize::from(inner.height.saturating_sub(
        if overlay.phase == WechatLoginPhase::NeedVerifyCode {
            5
        } else {
            3
        },
    ));
    let mut visual_rows: usize = 0;

    if overlay.qr_lines.is_empty() {
        lines.push(Line::raw(""));
        visual_rows += 1;
        lines.push(
            Line::from(Span::styled(
                linebreak::clip(&overlay.message, inner.width.saturating_sub(2)),
                phase_style,
            ))
            .alignment(Alignment::Center),
        );
        visual_rows += 1;
    } else {
        let too_small = overlay.qr_lines.len() > max_qr_rows || qr_w > inner.width;
        if too_small {
            let warn_msg = t(
                lang,
                "终端窗口尺寸不足以完整展示二维码，请放大窗口或按 C 复制链接 / 运行 sai wechat login",
                "Terminal too small for QR code. Enlarge window, press C to copy URL, or run `sai wechat login`",
            );
            let wrapped_rows = warn_msg
                .width()
                .div_ceil(usize::from(inner.width.max(1)))
                .max(1);
            lines.push(Line::raw(""));
            visual_rows += 1;
            lines.push(
                Line::from(Span::styled(warn_msg, theme::warn())).alignment(Alignment::Center),
            );
            visual_rows += wrapped_rows;
        } else {
            for row in &overlay.qr_lines {
                lines.push(
                    Line::from(Span::styled(row.clone(), qr_style)).alignment(Alignment::Center),
                );
                visual_rows += 1;
            }
        }
        lines.push(Line::raw(""));
        visual_rows += 1;
        lines.push(
            Line::from(Span::styled(
                linebreak::clip(&overlay.message, inner.width.saturating_sub(2)),
                phase_style,
            ))
            .alignment(Alignment::Center),
        );
        visual_rows += 1;
    }

    if !overlay.qr_url.is_empty() && visual_rows < usize::from(inner.height) {
        let clipped_url = linebreak::clip(&overlay.qr_url, inner.width.saturating_sub(2));
        lines.push(
            Line::from(Span::styled(clipped_url, theme::faint())).alignment(Alignment::Center),
        );
        visual_rows += 1;
    }

    // 3. 若微信触发安全验证码，按实际折行后的视觉行数定位单行验证码输入槽并校验边界
    let mut verify_cursor: Option<(u16, u16)> = None;
    if overlay.phase == WechatLoginPhase::NeedVerifyCode
        && visual_rows + 1 < usize::from(inner.height)
    {
        lines.push(Line::raw(""));
        let input_row = (visual_rows + 1) as u16;
        let cy = inner.y.saturating_add(input_row);
        let input_text = if overlay.verify_input.is_empty() {
            t(
                lang,
                "请直接输入手机收到的验证码…",
                "Enter the SMS verification code…",
            )
            .to_string()
        } else {
            overlay.verify_input.clone()
        };
        let input_style = if overlay.verify_input.is_empty() {
            theme::faint()
        } else {
            Style::new().fg(p.text).add_modifier(Modifier::BOLD)
        };
        let prefix = t(lang, "验证码: ", "Code: ");
        let total_w = prefix.width() + input_text.width();
        let line_x = inner.x + inner.width.saturating_sub(total_w as u16) / 2;
        let cur_offset = if overlay.verify_input.is_empty() {
            prefix.width()
        } else {
            prefix.width() + overlay.verify_input.width()
        };
        let cx = line_x
            .saturating_add(cur_offset as u16)
            .min(inner.right().saturating_sub(1));
        if cy < inner.bottom() {
            verify_cursor = Some((cx, cy));
        }
        lines.push(
            Line::from(vec![
                Span::styled(prefix, theme::accent_bold()),
                Span::styled(input_text, input_style),
            ])
            .alignment(Alignment::Center),
        );
    }

    frame.render_widget(
        Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }),
        inner,
    );
    verify_cursor
}

fn phase_badge(phase: WechatLoginPhase, lang: crate::i18n::UiLang) -> &'static str {
    use crate::i18n::t;
    match phase {
        WechatLoginPhase::Loading => t(lang, "加载中", "Loading"),
        WechatLoginPhase::Waiting => t(lang, "等待扫码", "Waiting"),
        WechatLoginPhase::Scanned => t(lang, "已扫码", "Scanned"),
        WechatLoginPhase::NeedVerifyCode => t(lang, "需验证码", "Verify Code"),
        WechatLoginPhase::Expired => t(lang, "已过期", "Expired"),
        WechatLoginPhase::Failed => t(lang, "失败", "Failed"),
    }
}
