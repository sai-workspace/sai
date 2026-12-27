//! 【用量统计】【数字格式】共用紧凑计数、精确计数、命中率与估算金额。

use super::Totals;

/// 【用量统计】【紧凑计数】按十进制缩写 n，返回去掉无效小数位的字符串。
pub fn compact(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let mut value = n as f64;
    for unit in ["K", "M", "B", "T", "P", "E"] {
        value /= 1000.0;
        if value < 999.95 {
            let s = format!("{value:.1}");
            return format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s));
        }
    }
    n.to_string()
}

/// 【用量统计】【精确计数】为整数 n 增加千位分隔符，返回完整数字。
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, ch) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(ch);
    }
    text
}

impl Totals {
    /// 【用量统计】【缓存命中率】无参数，返回缓存读取占全部提示 Token 比例，分母为零时返回占位符。
    pub fn hit_rate(self) -> String {
        let fresh = self.input as u128 + self.write as u128;
        let prompt = fresh + self.read as u128;
        if prompt == 0 {
            return "—".into();
        }
        if self.read == 0 {
            return "0%".into();
        }
        if fresh == 0 {
            return "100%".into();
        }
        let pct = 100.0 * self.read as f64 / prompt as f64;
        if (0.5..99.5).contains(&pct) {
            return format!("{pct:.0}%");
        }
        let s = format!("{:.2}", pct.clamp(0.01, 99.99));
        format!("{}%", s.trim_end_matches('0').trim_end_matches('.'))
    }

    /// 【用量统计】【估算费用】无参数，返回已记录的美元估算值。历史零值无法区分免费和未配置价格。
    pub fn cost(self) -> String {
        if self.priced == 0 || !self.cost_usd.is_finite() {
            return "—".into();
        }
        if self.cost_usd < 0.01 {
            return "<$0.01".into();
        }
        format!("≈${:.2}", self.cost_usd)
    }
}
