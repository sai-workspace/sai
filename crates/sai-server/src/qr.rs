//! 【远程网关】【二维码渲染】生成供 Winc 桌面端矢量绘制的布尔矩阵，以及供 `sai serve` 终端展示的 UTF-8 半块二维码。

use anyhow::{Context, Result};
use qrcode::{Color, QrCode};

/// 二维码布尔矩阵（含静默白边，供 GUI 逐格绘制）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    /// 含白边后的边长（模块数）
    pub size: usize,
    /// 按行优先存储的深色模块标记（`true` 为黑色像素块）
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// 从给定内容编码标准二维码矩阵（默认四周带 2 格静默白边）。
    ///
    /// 参数:
    /// - `content`: 二维码载荷文本（如 `#pair` 链接）
    ///
    /// 返回:
    /// - 成功时返回包含边长与模块数组的 `QrMatrix`
    pub fn encode(content: &str) -> Result<Self> {
        let code = QrCode::new(content.as_bytes()).context("生成配对二维码失败")?;
        let raw_w = code.width();
        let quiet = 2usize;
        let size = raw_w + quiet * 2;
        let mut modules = vec![false; size * size];
        for y in 0..raw_w {
            for x in 0..raw_w {
                if code[(x, y)] == Color::Dark {
                    modules[(y + quiet) * size + (x + quiet)] = true;
                }
            }
        }
        Ok(Self { size, modules })
    }

    /// 读取指定坐标 `(x, y)` 是否为深色模块。
    ///
    /// 参数:
    /// - `x`: 列坐标
    /// - `y`: 行坐标
    ///
    /// 返回:
    /// - 深色返回 `true`，浅色或越界返回 `false`
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        if x >= self.size || y >= self.size {
            return false;
        }
        self.modules[y * self.size + x]
    }

    /// 将二维码矩阵渲染为紧凑的终端 UTF-8 半块字符画（两行压缩为一行）。
    ///
    /// 返回:
    /// - 可直接打印到终端的多行 UTF-8 字符串
    pub fn render_terminal_utf8(&self) -> String {
        let mut out = String::new();
        let mut y = 0usize;
        while y < self.size {
            for x in 0..self.size {
                let top = self.is_dark(x, y);
                let bottom = if y + 1 < self.size {
                    self.is_dark(x, y + 1)
                } else {
                    false
                };
                // 使用白底黑码反转映射，在深色终端中也能保持高扫码识别率
                let ch = match (top, bottom) {
                    (false, false) => '█',
                    (false, true) => '▀',
                    (true, false) => '▄',
                    (true, true) => ' ',
                };
                out.push(ch);
            }
            out.push('\n');
            y += 2;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_qr_matrix_and_terminal_text() {
        let qr = QrMatrix::encode("https://demo.trycloudflare.com/m/#pair=abc123")
            .expect("编码二维码失败");
        assert!(qr.size >= 25);
        assert_eq!(qr.modules.len(), qr.size * qr.size);
        let rendered = qr.render_terminal_utf8();
        assert!(rendered.lines().count() >= 12);
    }
}
