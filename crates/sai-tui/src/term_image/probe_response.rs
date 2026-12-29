//! 终端图形能力启动探测应答解析器（参考 SAI `terminal_image/probe_response.rs`）。
//! 支持解析 Kitty `a=q` 图形应答、DA1 Sixel 设备属性及 CSI 16 t 单元格像素应答，
//! 同时无损保留探测期间用户输入的普通按键、鼠标或粘贴事件。

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

const MAX_RESPONSE: usize = 1024;
const MAX_CELL_SIZE_RESPONSE: usize = 32;
const KITTY_PREFIX: &str = "\x1b_G";
const DEVICE_PREFIX: &str = "\x1b[?";
const CELL_SIZE_PREFIX: &str = "\x1b[6;";

/// 终端启动探测可识别的单条协议应答。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeReply {
    Kitty(bool),
    Sixel(bool),
    CellSize(usize, usize),
}

/// 流式消费 `crossterm::event::Event`，剥离终端探针应答并保留普通用户输入事件。
pub(super) struct ProbeResponse {
    id: u32,
    text: String,
    pending: Vec<usize>,
    input: Vec<Option<Event>>,
}

impl ProbeResponse {
    /// 创建绑定指定 Kitty 查询编号的应答解析器。
    ///
    /// 参数:
    /// - `id`: 本次 Kitty `a=q` 查询使用的图片编号 `i`
    ///
    /// 返回:
    /// - 空解析器状态
    pub(super) fn new(id: u32) -> Self {
        Self {
            id,
            text: String::new(),
            pending: Vec::new(),
            input: Vec::new(),
        }
    }

    /// 推入一条终端事件，若构成完整探测应答则消费对应事件片段并返回解析结果。
    ///
    /// 参数:
    /// - `event`: 从终端读取的事件
    ///
    /// 返回:
    /// - 命中完整协议应答时返回 `Some(ProbeReply)`，否则返回 `None`
    pub(super) fn push(&mut self, event: Event) -> Option<ProbeReply> {
        let index = self.input.len();
        self.input.push(Some(event));
        let fragment = event_fragment(self.input[index].as_ref()?)?;

        // 1. 新的 ESC 前导若不属于当前 Kitty APC 结尾 ST，则重置之前的半截匹配并归还普通输入
        if fragment.starts_with('\x1b')
            && !self.text.is_empty()
            && !(self.text.starts_with(KITTY_PREFIX)
                && (fragment == "\x1b" || fragment == "\x1b\\"))
        {
            self.reset_pending();
        }
        self.text.push_str(&fragment);
        self.pending.push(index);

        // 2. 仍处于三种目标应答前缀之中时继续等待后续事件
        if KITTY_PREFIX.starts_with(&self.text)
            || DEVICE_PREFIX.starts_with(&self.text)
            || CELL_SIZE_PREFIX.starts_with(&self.text)
        {
            return None;
        }

        // 3. 解析 Kitty APC 应答：`\x1b_Gi=<id>;OK\x1b\\`
        if let Some(body) = self.text.strip_prefix(KITTY_PREFIX) {
            if let Some(body) = body.strip_suffix("\x1b\\") {
                let supported = matching_kitty_status(body, self.id);
                self.discard_response();
                return supported.map(ProbeReply::Kitty);
            }
            if self.text.len() <= MAX_RESPONSE {
                return None;
            }
            self.discard_response();
            return Some(ProbeReply::Kitty(false));
        }

        // 4. 解析 DA1 主设备属性应答（能力码 4 表示 Sixel）：`\x1b[?62;4;...c`
        if let Some(body) = self.text.strip_prefix(DEVICE_PREFIX) {
            if let Some(attrs) = body.strip_suffix('c') {
                let supported = parse_sixel_attribute(attrs);
                self.discard_response();
                return supported.map(ProbeReply::Sixel);
            }
            if self.text.len() <= MAX_RESPONSE
                && body.bytes().all(|b| b.is_ascii_digit() || b == b';')
            {
                return None;
            }
        }

        // 5. 解析 CSI 16 t 单元格像素尺寸应答：`\x1b[6;<height>;<width>t`
        if let Some(body) = self.text.strip_prefix(CELL_SIZE_PREFIX) {
            if let Some(dims) = body.strip_suffix('t') {
                let size = parse_cell_size_dims(dims);
                self.discard_response();
                return size.map(|(w, h)| ProbeReply::CellSize(w, h));
            }
            if self.text.len() <= MAX_CELL_SIZE_RESPONSE
                && body.bytes().all(|b| b.is_ascii_digit() || b == b';')
            {
                return None;
            }
        }

        self.reset_pending();
        None
    }

    /// 【终端启动】【应答前缀】无参数，返回是否已确认图像前缀，没有待定片段时返回空值。
    #[cfg(not(windows))]
    pub(super) fn pending_prefix(&self) -> Option<bool> {
        (!self.text.is_empty()).then(|| self.text.starts_with(KITTY_PREFIX))
    }

    /// 【终端启动】【释放输入】将已经确定与控制序列无关的事件按原始顺序移入 out，无返回值。
    #[cfg(not(windows))]
    pub(super) fn drain_ready(&mut self, out: &mut Vec<Event>) {
        if self.pending.is_empty() {
            out.extend(self.input.drain(..).flatten());
        }
    }

    #[cfg(test)]
    /// 结束当前轮次查询，丢弃已确认属于协议前缀的残缺片段，并归还所有未消费的普通输入事件。
    pub(super) fn into_input(mut self) -> Vec<Event> {
        self.finish_query();
        self.input.into_iter().flatten().collect()
    }

    /// 切换探测序列前清理半截协议残留，保留尚未确认属于协议的普通按键。
    pub(super) fn finish_query(&mut self) {
        if self.text.starts_with(KITTY_PREFIX)
            || self.text.starts_with(DEVICE_PREFIX)
            || self.text.starts_with(CELL_SIZE_PREFIX)
        {
            self.discard_response();
        }
        self.reset_pending();
    }

    fn reset_pending(&mut self) {
        self.pending.clear();
        self.text.clear();
    }

    fn discard_response(&mut self) {
        for index in self.pending.drain(..) {
            self.input[index] = None;
        }
        self.text.clear();
    }
}

fn matching_kitty_status(body: &str, id: u32) -> Option<bool> {
    let (control, status) = body.split_once(';')?;
    let response_id = control.split(',').find_map(|field| {
        field
            .strip_prefix("i=")
            .and_then(|value| value.parse::<u32>().ok())
    });
    (response_id == Some(id)).then_some(status == "OK")
}

fn parse_sixel_attribute(attributes: &str) -> Option<bool> {
    let fields: Option<Vec<u16>> = attributes.split(';').map(|v| v.parse().ok()).collect();
    let fields = fields?;
    Some(fields.iter().skip(1).any(|v| *v == 4))
}

/// 解析 CSI 16 t 响应正文 `<height>;<width>` 为 `(cell_width_px, cell_height_px)`。
pub(super) fn parse_cell_size_dims(dims: &str) -> Option<(usize, usize)> {
    let mut parts = dims.split(';');
    let height: usize = parts.next()?.parse().ok()?;
    let width: usize = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if (2..=128).contains(&width) && (4..=256).contains(&height) {
        Some((width, height))
    } else {
        None
    }
}

/// 将 crossterm 解析后的按键事件还原为可用于匹配终端转义应答的 ASCII 片段。
fn event_fragment(event: &Event) -> Option<String> {
    let Event::Key(key) = event else {
        return None;
    };
    if key.kind != KeyEventKind::Press
        || key.modifiers.intersects(
            KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
        )
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some("\x1b".to_string()),
        KeyCode::Char(ch) if ch.is_ascii() && !ch.is_control() => {
            let prefix = if key.modifiers.contains(KeyModifiers::ALT) {
                "\x1b"
            } else {
                ""
            };
            Some(format!("{prefix}{ch}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, mods))
    }

    #[test]
    fn parses_kitty_ok_reply_and_preserves_interleaved_user_keys() {
        let mut resp = ProbeResponse::new(314159265);
        // 用户提前敲下的普通字符 + 终端返回的 Kitty OK 应答
        assert_eq!(resp.push(key(KeyCode::Char('h'), KeyModifiers::NONE)), None);
        assert_eq!(resp.push(key(KeyCode::Char('_'), KeyModifiers::ALT)), None);
        for ch in "Gi=314159265;OK".chars() {
            assert_eq!(resp.push(key(KeyCode::Char(ch), KeyModifiers::NONE)), None);
        }
        let reply = resp.push(key(KeyCode::Char('\\'), KeyModifiers::ALT));
        assert_eq!(reply, Some(ProbeReply::Kitty(true)));

        let remaining = resp.into_input();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0], key(KeyCode::Char('h'), KeyModifiers::NONE));
    }

    #[test]
    fn parses_cell_pixel_size_and_sixel_da1_replies() {
        let mut resp = ProbeResponse::new(1);
        assert_eq!(resp.push(key(KeyCode::Char('['), KeyModifiers::ALT)), None);
        for ch in "6;20;10".chars() {
            assert_eq!(resp.push(key(KeyCode::Char(ch), KeyModifiers::NONE)), None);
        }
        assert_eq!(
            resp.push(key(KeyCode::Char('t'), KeyModifiers::NONE)),
            Some(ProbeReply::CellSize(10, 20))
        );

        assert_eq!(resp.push(key(KeyCode::Char('['), KeyModifiers::ALT)), None);
        for ch in "?62;4;22".chars() {
            assert_eq!(resp.push(key(KeyCode::Char(ch), KeyModifiers::NONE)), None);
        }
        assert_eq!(
            resp.push(key(KeyCode::Char('c'), KeyModifiers::NONE)),
            Some(ProbeReply::Sixel(true))
        );
        assert!(resp.into_input().is_empty());
    }
}
