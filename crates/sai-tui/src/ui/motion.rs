//! 【状态动效】【语义动效引擎】落地 Demo 选型：
//! - 思考/推理（`think`）采用 Logic 方案：`· : ∴ ∷` 往返凝聚（1.4s）与真彩亮度阶梯
//! - 其余原 baseline 槽位全部采用 Ember（萤火）方案：
//!   - 工具/读取（`tool`）：双层平滑噪声余烬闪烁
//!   - 等待回答（`ask`）：1.4s 心跳双搏（lub-dub）
//!   - Todo 进行中（`todo`）：1.6s 短呼吸（非活跃静态 `•`）
//!   - 后台/侧栏运行中（`bg`）：250ms 量化 3.2s 慢呼吸
//!   - `/connect` 探测弹窗（`probe`）：8 只萤火虫独立噪声明灭游荡

use std::time::Duration;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::theme;

/// 高频槽位重绘节拍（与 `main.rs` 生成/探测期 32ms 重绘对齐）。
const HIGH_FREQ_STEP_MS: u64 = 32;
/// 后台槽位重绘节拍（与 `main.rs` 后台 250ms 重绘对齐）。
const BACKGROUND_STEP_MS: u64 = 250;
/// `/connect` 探测弹窗宽版萤火虫列宽。
pub const PROBE_WIDTH: usize = 8;

/// 单列动效采样结果（静态等宽字形 + 当前帧真彩样式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionCell {
    pub glyph: &'static str,
    pub style: Style,
}

impl MotionCell {
    /// 将采样结果转换为带空格尾缀的 `Span`（用于侧边栏与状态行左对齐），并可叠加底色样式。
    ///
    /// 参数:
    /// - `bg_patch`: 需要合并的背景样式（如悬停高亮底色）
    ///
    /// 返回:
    /// - 拼接尾随空格后的着色 `Span`
    pub fn padded_span(self, bg_patch: Style) -> Span<'static> {
        Span::styled(format!("{} ", self.glyph), self.style.patch(bg_patch))
    }
}

/// 将 `Duration` 转换为毫秒数（上限饱和至 `u64::MAX`）。
///
/// 参数:
/// - `elapsed`: 已流逝时长
///
/// 返回:
/// - 对应毫秒数
pub fn elapsed_ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// 按给定步长量化时间，确保动效采样与真实重绘节拍一致。
///
/// 参数:
/// - `t_ms`: 原始毫秒时间
/// - `step_ms`: 量化步长（毫秒）
///
/// 返回:
/// - 量化后的毫秒时间
fn quantize(t_ms: u64, step_ms: u64) -> u64 {
    t_ms.checked_div(step_ms)
        .map_or(t_ms, |steps| steps * step_ms)
}

/// 计算时间在周期内的归一化相位 `[0, 1)`。
///
/// 参数:
/// - `t_ms`: 毫秒时间
/// - `period_ms`: 周期长度（毫秒）
///
/// 返回:
/// - 归一化相位
fn phase(t_ms: u64, period_ms: u64) -> f64 {
    (t_ms % period_ms) as f64 / period_ms as f64
}

/// 正弦缓入缓出函数。
///
/// 参数:
/// - `x`: `[0, 1]` 区间进度
///
/// 返回:
/// - 缓动后进度
fn ease_in_out_sine(x: f64) -> f64 {
    -(std::f64::consts::PI * x).cos() * 0.5 + 0.5
}

/// 往返三角波：`0 -> 1 -> 0`。
///
/// 参数:
/// - `t_ms`: 毫秒时间
/// - `period_ms`: 往返周期（毫秒）
///
/// 返回:
/// - `[0, 1]` 区间幅度
fn ping_pong(t_ms: u64, period_ms: u64) -> f64 {
    let p = phase(t_ms, period_ms);
    if p < 0.5 { p * 2.0 } else { 2.0 - p * 2.0 }
}

/// 非对称呼吸曲线：吸气段缓升，呼气段缓降。
///
/// 参数:
/// - `t_ms`: 毫秒时间
/// - `period_ms`: 呼吸周期（毫秒）
/// - `inhale_ratio`: 吸气段占比
///
/// 返回:
/// - `[0, 1]` 区间呼吸幅度
fn breath(t_ms: u64, period_ms: u64, inhale_ratio: f64) -> f64 {
    let p = phase(t_ms, period_ms);
    if p < inhale_ratio {
        ease_in_out_sine(p / inhale_ratio)
    } else {
        1.0 - ease_in_out_sine((p - inhale_ratio) / (1.0 - inhale_ratio))
    }
}

/// 心跳双搏曲线（lub-dub）：一次强搏、一次弱搏，随后静息。
///
/// 参数:
/// - `t_ms`: 毫秒时间
/// - `period_ms`: 心跳周期（毫秒）
///
/// 返回:
/// - `[0, 1]` 区间心跳幅度
fn heartbeat(t_ms: u64, period_ms: u64) -> f64 {
    let local = (t_ms % period_ms) as f64;
    let beat = |start_ms: f64, peak: f64| -> f64 {
        let dt = local - start_ms;
        if dt < 0.0 {
            return 0.0;
        }
        // 1. 70ms 快速起搏，之后按指数衰减回落
        if dt < 70.0 {
            peak * ease_in_out_sine(dt / 70.0)
        } else {
            peak * (-(dt - 70.0) / 87.0).exp()
        }
    };
    beat(0.0, 1.0).max(beat(240.0, 0.72)).clamp(0.0, 1.0)
}

/// 32 位整数确定性哈希，映射到 `[0, 1)`。
///
/// 参数:
/// - `n`: 整数种子
///
/// 返回:
/// - 伪随机浮点值
fn hash01(n: i32) -> f64 {
    let mut v = n as u32;
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb_352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846c_a68b);
    v ^= v >> 16;
    (v as f64) / 4_294_967_296.0
}

/// 一维平滑值噪声（smoothstep 插值），用于火光与萤火虫连续闪烁。
///
/// 参数:
/// - `x`: 采样坐标
/// - `seed`: 噪声通道种子
///
/// 返回:
/// - `[0, 1)` 噪声值
fn smooth_noise(x: f64, seed: i32) -> f64 {
    let i = x.floor() as i32;
    let f = x - (i as f64);
    let a = hash01(
        i.wrapping_mul(374_761_393)
            .wrapping_add(seed.wrapping_mul(668_265_263)),
    );
    let b = hash01(
        i.wrapping_add(1)
            .wrapping_mul(374_761_393)
            .wrapping_add(seed.wrapping_mul(668_265_263)),
    );
    let u = f * f * (3.0 - 2.0 * f);
    a + (b - a) * u
}

/// 线性 RGB 混色（采用四舍五入减少低幅色阶量化误差）。
///
/// 参数:
/// - `from`: 起始 RGB
/// - `to`: 目标 RGB
/// - `ratio`: 混合比例 `[0, 1]`
///
/// 返回:
/// - 混合后的 RGB 三元组
fn blend_rgb(from: (u8, u8, u8), to: (u8, u8, u8), ratio: f64) -> (u8, u8, u8) {
    let r = ratio.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| {
        ((b as f64) * r + (a as f64) * (1.0 - r))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
}

/// 计算 RGB 颜色的 Rec.601 感知亮度（0..=255）。
fn rgb_luma(rgb: (u8, u8, u8)) -> f64 {
    0.299 * (rgb.0 as f64) + 0.587 * (rgb.1 as f64) + 0.114 * (rgb.2 as f64)
}

/// 按归一化幅度构造当前主题色阶样式（0 为弱化底色，0.7 为强调色，1.0 为峰值高光，>=0.82 加粗）。
///
/// 针对浅色主题自动将低端色阶向背景柔和衰减，并将峰值向饱和深强调色收敛，
/// 避免浅色纸感/日间主题下低幅度对比度压缩与 `probe_spans` 突兀闪现。
///
/// 参数:
/// - `amp`: 归一化亮度幅度 `[0, 1]`
///
/// 返回:
/// - 适配深色/浅色/透明及非真彩终端的 `Style`
fn ramp_style(amp: f64) -> Style {
    let p = theme::palette();
    let a = amp.clamp(0.0, 1.0);
    match (p.faint, p.accent) {
        (Color::Rgb(fr, fg, fb), Color::Rgb(ar, ag, ab)) => {
            let is_light_bg = match p.background {
                Color::Rgb(br, bg, bb) => rgb_luma((br, bg, bb)) > 128.0,
                _ => false,
            };
            // 1. 浅色基底将低端向背景柔和衰减 48% 以恢复呼吸动态范围，高光向饱和深色收敛保持色相纯净
            let floor = match p.background {
                Color::Rgb(br, bg, bb) if is_light_bg => {
                    blend_rgb((fr, fg, fb), (br, bg, bb), 0.48)
                }
                _ => (fr, fg, fb),
            };
            let peak = if is_light_bg {
                (
                    ((ar as f64) * 0.72).round() as u8,
                    ((ag as f64) * 0.72).round() as u8,
                    ((ab as f64) * 0.72).round() as u8,
                )
            } else {
                match p.text {
                    Color::Rgb(tr, tg, tb) => blend_rgb((ar, ag, ab), (tr, tg, tb), 0.4),
                    _ => blend_rgb((ar, ag, ab), (255, 255, 255), 0.32),
                }
            };
            // 2. 分段插值得到当前幅度对应的真彩色
            let (r, g, b) = if a <= 0.7 {
                blend_rgb(floor, (ar, ag, ab), a / 0.7)
            } else {
                blend_rgb((ar, ag, ab), peak, (a - 0.7) / 0.3)
            };
            let base = Style::new().fg(Color::Rgb(r, g, b));
            if a >= 0.82 {
                base.add_modifier(Modifier::BOLD)
            } else {
                base
            }
        }
        _ => {
            if a < 0.35 {
                Style::new().fg(p.faint)
            } else if a >= 0.82 {
                Style::new().fg(p.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(p.accent)
            }
        }
    }
}

/// 按 Ember 圆点字形阶梯选择单列符号（`·` -> `∙` -> `•` -> `●`）。
///
/// 参数:
/// - `amp`: 归一化亮度幅度
///
/// 返回:
/// - 对应圆点字形
fn pick_dot_glyph(amp: f64) -> &'static str {
    if amp >= 0.84 {
        "●"
    } else if amp >= 0.58 {
        "•"
    } else if amp >= 0.32 {
        "∙"
    } else {
        "·"
    }
}

/// 思考/推理槽位（Logic 方案）：推理符号 `· : ∴ ∷` 按 1.4s 往返凝聚并叠加亮度渐变。
///
/// 参数:
/// - `t_ms`: 应用运行时长（毫秒）
///
/// 返回:
/// - 当前帧的 Logic 推理单元格
pub fn think_indicator(t_ms: u64) -> MotionCell {
    const DEDUCE: [&str; 4] = ["·", ":", "∴", "∷"];
    let t = quantize(t_ms, HIGH_FREQ_STEP_MS);
    let x = ping_pong(t, 1400);
    let idx = ((x * (DEDUCE.len() as f64)).floor() as usize).min(DEDUCE.len() - 1);
    let amp = 0.3 + 0.7 * x;
    MotionCell {
        glyph: DEDUCE[idx],
        style: ramp_style(amp),
    }
}

/// 工具/读取执行中槽位（Ember 方案）：双层平滑噪声驱动的余烬不规则闪烁。
///
/// 参数:
/// - `t_ms`: 应用运行时长（毫秒）
///
/// 返回:
/// - 当前帧的 Ember 执行单元格
pub fn tool_indicator(t_ms: u64) -> MotionCell {
    let t = quantize(t_ms, HIGH_FREQ_STEP_MS) as f64;
    let n = 0.65 * smooth_noise(t / 110.0, 3) + 0.35 * smooth_noise(t / 37.0, 7);
    let amp = 0.35 + 0.65 * n;
    MotionCell {
        glyph: if amp >= 0.8 { "●" } else { "•" },
        style: ramp_style(amp),
    }
}

/// 等待回答槽位（Ember 方案）：1.4s 心跳双搏（强搏后跟一次弱搏），提示用户操作。
///
/// 参数:
/// - `t_ms`: 应用运行时长（毫秒）
///
/// 返回:
/// - 当前帧的 Ember 等待回答单元格
pub fn ask_indicator(t_ms: u64) -> MotionCell {
    let t = quantize(t_ms, HIGH_FREQ_STEP_MS);
    let amp = 0.18 + 0.82 * heartbeat(t, 1400);
    MotionCell {
        glyph: pick_dot_glyph(amp),
        style: ramp_style(amp),
    }
}

/// Todo 进行中槽位（Ember 方案）：活跃时 1.6s 短呼吸，非活跃时静止在中亮度 `•`。
///
/// 参数:
/// - `t_ms`: 应用运行时长（毫秒）
/// - `active`: 当前会话是否处于活跃生成态
///
/// 返回:
/// - 当前帧的 Ember Todo 单元格
pub fn todo_indicator(t_ms: u64, active: bool) -> MotionCell {
    if !active {
        return MotionCell {
            glyph: "•",
            style: ramp_style(0.55),
        };
    }
    let t = quantize(t_ms, HIGH_FREQ_STEP_MS);
    let amp = 0.25 + 0.75 * breath(t, 1600, 0.45);
    MotionCell {
        glyph: if amp >= 0.7 { "●" } else { "•" },
        style: ramp_style(amp),
    }
}

/// 后台/侧栏运行中槽位（Ember 方案）：按 250ms 量化采样 3.2s 慢呼吸，压低亮度上限保持安静。
///
/// 参数:
/// - `t_ms`: 应用运行时长（毫秒）
///
/// 返回:
/// - 当前帧的 Ember 后台单元格
pub fn background_indicator(t_ms: u64) -> MotionCell {
    let t = quantize(t_ms, BACKGROUND_STEP_MS);
    let amp = 0.2 + 0.55 * breath(t, 3200, 0.5);
    MotionCell {
        glyph: if amp >= 0.5 { "•" } else { "∙" },
        style: ramp_style(amp),
    }
}

/// 静态运行态子代理图标（Ember 风格静态点，与正文子代理卡片约定一致）。
///
/// 返回:
/// - 静态中亮度 `•` 单元格
pub fn static_ember_indicator() -> MotionCell {
    MotionCell {
        glyph: "•",
        style: ramp_style(0.65),
    }
}

/// `/connect` 模型探测宽版动效（Ember 方案）：8 只萤火虫各自按独立噪声明灭游荡。
///
/// 参数:
/// - `t_ms`: 探测开始后的时长（毫秒）
///
/// 返回:
/// - 固定 8 格宽度的着色 `Span` 列表
pub fn probe_spans(t_ms: u64) -> Vec<Span<'static>> {
    let t = quantize(t_ms, HIGH_FREQ_STEP_MS) as f64;
    let mut out = Vec::with_capacity(PROBE_WIDTH);
    for i in 0..PROBE_WIDTH {
        let n = smooth_noise(t / 650.0 + (i as f64) * 7.31, 11 + i as i32);
        let amp = ((n - 0.3) / 0.7).clamp(0.0, 1.0);
        if amp < 0.08 {
            out.push(Span::raw(" "));
            continue;
        }
        let glyph = if amp >= 0.85 {
            "●"
        } else if amp >= 0.5 {
            "•"
        } else {
            "·"
        };
        out.push(Span::styled(glyph, ramp_style(amp)));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn think_uses_logic_deduce_sequence() {
        let mut seen = HashSet::new();
        for t in (0..1400).step_by(32) {
            let cell = think_indicator(t);
            assert!(
                matches!(cell.glyph, "·" | ":" | "∴" | "∷"),
                "unexpected Logic glyph: {}",
                cell.glyph
            );
            seen.insert(cell.glyph);
        }
        assert_eq!(
            seen.len(),
            4,
            "Logic think should cycle through all 4 glyphs: {seen:?}"
        );
    }

    #[test]
    fn ember_slots_produce_expected_glyphs_and_quantization() {
        // 1. 工具余烬闪烁
        let mut tool_glyphs = HashSet::new();
        for t in (0..4000).step_by(32) {
            let c = tool_indicator(t);
            assert!(matches!(c.glyph, "•" | "●"));
            tool_glyphs.insert(c.glyph);
        }
        assert!(tool_glyphs.contains("•"));

        // 2. 等待回答心跳双搏
        assert_eq!(ask_indicator(64).glyph, "●");
        assert_eq!(ask_indicator(960).glyph, "·");

        // 3. Todo 活跃呼吸与静止态
        assert_eq!(todo_indicator(500, false).glyph, "•");
        let mut todo_seen = HashSet::new();
        for t in (0..1600).step_by(32) {
            let c = todo_indicator(t, true);
            assert!(matches!(c.glyph, "•" | "●"));
            todo_seen.insert(c.glyph);
        }
        assert_eq!(todo_seen.len(), 2);

        // 4. 后台 250ms 量化慢呼吸
        assert_eq!(background_indicator(0), background_indicator(240));
        assert!(matches!(background_indicator(1600).glyph, "•" | "∙"));

        // 5. 探测 8 格固定宽度
        let spans = probe_spans(1280);
        assert_eq!(spans.len(), PROBE_WIDTH);
    }
}
