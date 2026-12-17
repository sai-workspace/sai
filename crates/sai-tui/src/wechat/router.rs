//! 【微信接入】【多实例路由器】维护在线 `agy-tui` 实例注册表、最近活跃会话焦点、
//! `/ls` 与 `/use` 管理指令、`#N`/`@N`/项目名定向解析、多权限/提问卡防串台保护以及发图 `/end` 暂存。

use std::collections::BTreeMap;

use crate::clipboard::LoadedImage;

use super::buffer::{BufferAction, WechatMediaBuffer};
use super::ipc::{InstanceActivity, OutboundKind};

/// 注册到 Broker 的单个 `agy-tui` 会话元信息。
#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub id: u32,
    pub cwd: String,
    pub project_name: String,
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub activity: InstanceActivity,
    pub last_active_seq: u64,
}

/// 路由器处理一条微信入站消息后给出的执行动作。
#[derive(Debug)]
pub enum RouteDecision {
    /// 将原始文本与图片投递给目标 `agy-tui` 实例（不修改用户提示词）
    DeliverToInstance {
        instance_id: u32,
        text: String,
        images: Vec<LoadedImage>,
    },
    /// 由 Broker 直接回复微信用户（如 `/ls`、`/use`、发图暂存回执、多卡冲突提醒）
    ReplyUser(String),
}

/// Broker 侧多会话路由与发图暂存状态机。
#[derive(Debug, Default)]
pub struct SessionRouter {
    sessions: BTreeMap<u32, SessionEntry>,
    active_id: Option<u32>,
    seq: u64,
    staged: BTreeMap<String, StagedMedia>,
}

#[derive(Debug, Default)]
struct StagedMedia {
    buffer: WechatMediaBuffer,
    target_id: Option<u32>,
}

impl SessionRouter {
    /// 【微信接入】【注册实例】分配最小可用短编号（#1, #2, ...）并记录会话元数据。
    ///
    /// 参数:
    /// - `cwd`: 工作目录路径
    /// - `project_name`: 工作目录名
    /// - `session_id`: 可选 ACP 会话 ID
    /// - `title`: 可选会话标题
    /// - `model`: 可选当前模型名
    /// - `activity`: 初始活动状态
    ///
    /// 返回:
    /// - 分配给该实例的编号 `id`
    pub fn register(
        &mut self,
        cwd: String,
        project_name: String,
        session_id: Option<String>,
        title: Option<String>,
        model: Option<String>,
        activity: InstanceActivity,
    ) -> u32 {
        let id = (1u32..)
            .find(|cand| !self.sessions.contains_key(cand))
            .unwrap_or(1);
        let seq = self.next_seq();
        self.sessions.insert(
            id,
            SessionEntry {
                id,
                cwd,
                project_name,
                session_id,
                title,
                model,
                activity,
                last_active_seq: seq,
            },
        );
        // 1. 尚无焦点时自动聚焦到首个上线实例
        if self.active_id.is_none() {
            self.active_id = Some(id);
        }
        id
    }

    /// 【微信接入】【注销实例】移除已断开的 `agy-tui` 实例，并在必要时回退最近活跃焦点。
    ///
    /// 参数:
    /// - `id`: 断开连接的实例编号
    pub fn unregister(&mut self, id: u32) {
        self.sessions.remove(&id);
        for media in self.staged.values_mut() {
            if media.target_id == Some(id) {
                media.target_id = None;
            }
        }
        if self.active_id == Some(id) {
            self.active_id = self.most_recently_active_id();
        }
    }

    /// 判断当前是否没有任何在线实例。
    ///
    /// 返回:
    /// - 无在线实例返回 `true`
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// 更新指定实例的工作区、模型、会话元信息与活动状态（空闲 / 运行中 / 等待权限 / 等待提问 / 等待选择）。
    ///
    /// 参数:
    /// - `id`: 实例编号
    /// - `cwd`: 可选最新工作目录
    /// - `project_name`: 可选最新项目名
    /// - `session_id`: 最新 ACP 会话 ID
    /// - `title`: 最新会话标题
    /// - `model`: 可选最新模型名
    /// - `activity`: 最新活动状态
    #[allow(clippy::too_many_arguments)]
    pub fn update_state(
        &mut self,
        id: u32,
        cwd: Option<String>,
        project_name: Option<String>,
        session_id: Option<String>,
        title: Option<String>,
        model: Option<String>,
        activity: InstanceActivity,
    ) {
        if let Some(entry) = self.sessions.get_mut(&id) {
            if let Some(new_cwd) = cwd
                && !new_cwd.trim().is_empty()
            {
                entry.cwd = new_cwd;
            }
            if let Some(new_proj) = project_name
                && !new_proj.trim().is_empty()
            {
                entry.project_name = new_proj;
            }
            entry.session_id = session_id;
            entry.title = title;
            if model.is_some() {
                entry.model = model;
            }
            entry.activity = activity;
        }
    }

    /// 【微信接入】【格式化出站并更新最近焦点】当某实例主动向微信推送正文或卡片时，
    /// 将其设为最新活跃会话并为出站消息加上 `[#N project]` 来源标识。
    ///
    /// 参数:
    /// - `id`: 发起推送的实例编号
    /// - `kind`: 推送消息类型
    /// - `raw_text`: 原始待发正文或卡片内容
    ///
    /// 返回:
    /// - 带清晰来源标识的微信文本
    pub fn prepare_outbound(&mut self, id: u32, kind: OutboundKind, raw_text: &str) -> String {
        let seq = self.next_seq();
        let tag = if let Some(entry) = self.sessions.get_mut(&id) {
            entry.last_active_seq = seq;
            self.active_id = Some(id);
            format!("[#{} {}]", entry.id, entry.project_name)
        } else {
            format!("[#{id}]")
        };

        let multi = self.sessions.len() > 1;
        let trimmed = raw_text.trim();
        match kind {
            OutboundKind::TurnReply => format!("{tag}\n{trimmed}"),
            OutboundKind::PermissionCard | OutboundKind::ElicitationCard => {
                if multi {
                    format!("{tag}\n{trimmed}\n(多会话并行，回复可带 #{id} 前缀定向发送)")
                } else {
                    format!("{tag}\n{trimmed}")
                }
            }
        }
    }

    /// 【微信接入】【路由入站消息】接收发送者、正文和图片，返回投递或回复结果，暂存图文只归原发送者。
    pub fn route_inbound(
        &mut self,
        sender: &str,
        text: String,
        images: Vec<LoadedImage>,
    ) -> RouteDecision {
        let mut media = self.staged.remove(sender).unwrap_or_default();
        let decision = self.route_message(&mut media, text, images);
        if media.buffer.image_count() > 0 {
            self.staged.insert(sender.to_owned(), media);
        }
        decision
    }

    /// 【微信接入】【路由选择】传入发送者的暂存内容、本条正文和图片，返回管理指令回复或目标会话。
    fn route_message(
        &mut self,
        media: &mut StagedMedia,
        text: String,
        images: Vec<LoadedImage>,
    ) -> RouteDecision {
        let trimmed = text.trim();

        // 1. Broker 内置会话管理指令（/ls、/list、/sessions、/use、/to）绝不转发给 agy-cli
        if images.is_empty() {
            if is_list_command(trimmed) {
                return RouteDecision::ReplyUser(self.format_session_list());
            }
            if let Some(target_arg) = strip_use_command(trimmed) {
                return self.handle_use_command(target_arg);
            }
        }

        // 2. 处理 `/end`（支持 `/end`、`/end 补充内容`、`/end #2 补充内容`）与暂存态 `/cancel`
        if let Some(after_end) = strip_cmd_prefix(trimmed, "/end") {
            let (explicit_target, clean_tail) = self.extract_target_prefix(after_end);
            match media.buffer.handle_message(
                if clean_tail.is_empty() {
                    "/end".to_string()
                } else {
                    format!("/end {clean_tail}")
                },
                images,
            ) {
                BufferAction::Flush { text, images } => {
                    let chosen = explicit_target
                        .or(media.target_id.take())
                        .filter(|id| self.sessions.contains_key(id))
                        .or_else(|| self.resolve_default_target());
                    media.target_id = None;
                    return match chosen {
                        Some(id) => {
                            self.touch_active(id);
                            RouteDecision::DeliverToInstance {
                                instance_id: id,
                                text,
                                images,
                            }
                        }
                        None => RouteDecision::ReplyUser(
                            "当前没有已启用微信接入的 agy-tui 会话。".into(),
                        ),
                    };
                }
                BufferAction::Notice(msg) | BufferAction::Buffered { ack: msg } => {
                    return RouteDecision::ReplyUser(msg);
                }
                BufferAction::SubmitNow { .. } => unreachable!(),
            }
        }

        // 3. 解析显式前缀（`#2 内容`、`@2 内容`、`#项目名 内容`）
        let (explicit_target, stripped_text) = self.extract_target_prefix(trimmed);
        if let Some(target_id) = explicit_target {
            if images.is_empty() && stripped_text.is_empty() {
                self.touch_active(target_id);
                let label = self.instance_label(target_id);
                return RouteDecision::ReplyUser(format!("已切换默认会话为 {label}。"));
            }
            self.touch_active(target_id);
            if !images.is_empty() {
                media.target_id = Some(target_id);
                return match media
                    .buffer
                    .handle_message(stripped_text.to_string(), images)
                {
                    BufferAction::Buffered { ack } | BufferAction::Notice(ack) => {
                        RouteDecision::ReplyUser(format!(
                            "[{}] {ack}",
                            self.instance_label(target_id)
                        ))
                    }
                    BufferAction::Flush { text, images }
                    | BufferAction::SubmitNow { text, images } => {
                        RouteDecision::DeliverToInstance {
                            instance_id: target_id,
                            text,
                            images,
                        }
                    }
                };
            }
            return RouteDecision::DeliverToInstance {
                instance_id: target_id,
                text: stripped_text.to_string(),
                images: Vec::new(),
            };
        }

        // 4. 若当前不在发图暂存态且为非斜杠纯文本，优先检查是否存在等待审批/提问的会话（多卡时防串台）
        // 若当前焦点实例正处于用户主动触发的文本菜单选择态（WaitingDialog），不抢占其回复
        let active_in_dialog = self
            .resolve_default_target()
            .and_then(|id| self.sessions.get(&id))
            .is_some_and(|s| s.activity.is_waiting_dialog());
        if images.is_empty()
            && !active_in_dialog
            && !trimmed.starts_with('/')
            && media.target_id.is_none()
            && media.buffer.image_count() == 0
        {
            let waiting: Vec<&SessionEntry> = self
                .sessions
                .values()
                .filter(|s| s.activity.is_waiting_card())
                .collect();
            if waiting.len() == 1 {
                let target_id = waiting[0].id;
                self.touch_active(target_id);
                return RouteDecision::DeliverToInstance {
                    instance_id: target_id,
                    text,
                    images: Vec::new(),
                };
            }
            if waiting.len() >= 2 {
                let mut lines = vec!["当前有多个会话等待确认，请带编号回复避免串台：".to_string()];
                for item in waiting {
                    lines.push(format!(
                        "- #{} {} [{}]",
                        item.id,
                        item.project_name,
                        item.activity.label()
                    ));
                }
                lines.push("示例：#1 1 或 #2 y".to_string());
                return RouteDecision::ReplyUser(lines.join("\n"));
            }
        }

        // 5. 经过发图暂存状态机（收图暂存，普通纯文本立即路由至最近会话）
        let default_target = self.resolve_default_target();
        if !images.is_empty() && media.target_id.is_none() {
            media.target_id = default_target;
        }
        match media.buffer.handle_message(text, images) {
            BufferAction::Buffered { ack } | BufferAction::Notice(ack) => {
                if media.buffer.image_count() == 0 {
                    media.target_id = None;
                }
                let prefix = media
                    .target_id
                    .or(default_target)
                    .map(|id| format!("[{}] ", self.instance_label(id)))
                    .unwrap_or_default();
                RouteDecision::ReplyUser(format!("{prefix}{ack}"))
            }
            BufferAction::SubmitNow { text, images } | BufferAction::Flush { text, images } => {
                match default_target {
                    Some(id) => {
                        self.touch_active(id);
                        RouteDecision::DeliverToInstance {
                            instance_id: id,
                            text,
                            images,
                        }
                    }
                    None => RouteDecision::ReplyUser(
                        "当前没有已启用微信接入的 agy-tui 会话，请先在目标终端运行 /wechat on 或 --wechat。".into(),
                    ),
                }
            }
        }
    }

    fn handle_use_command(&mut self, arg: &str) -> RouteDecision {
        let needle = arg.trim();
        if needle.is_empty() {
            return RouteDecision::ReplyUser(format!(
                "用法: /use <编号或项目名>\n\n{}",
                self.format_session_list()
            ));
        }
        match self.resolve_selector(needle) {
            SelectorMatch::Found(id) => {
                self.touch_active(id);
                RouteDecision::ReplyUser(format!("已切换默认会话为 {}。", self.instance_label(id)))
            }
            SelectorMatch::Ambiguous(ids) => {
                let list = ids
                    .into_iter()
                    .map(|id| self.instance_label(id))
                    .collect::<Vec<_>>()
                    .join("、");
                RouteDecision::ReplyUser(format!(
                    "匹配到多个会话（{list}），请使用明确编号，例如 /use 1。"
                ))
            }
            SelectorMatch::NotFound => RouteDecision::ReplyUser(format!(
                "未找到会话「{needle}」。\n\n{}",
                self.format_session_list()
            )),
        }
    }

    fn format_session_list(&self) -> String {
        if self.sessions.is_empty() {
            return "当前没有已接入微信的 agy-tui 会话。".into();
        }
        let mut lines = vec![format!("当前在线实例 ({}):", self.sessions.len())];
        for entry in self.sessions.values() {
            let mark = if self.active_id == Some(entry.id) {
                "*"
            } else {
                " "
            };
            let model_tail = entry
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(|m| format!(" · {m}"))
                .unwrap_or_default();
            let title_tail = entry
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| format!(" · {t}"))
                .unwrap_or_default();
            lines.push(format!(
                "{mark} #{} {} [{}]{model_tail}{title_tail}",
                entry.id,
                entry.project_name,
                entry.activity.label()
            ));
        }
        lines.push(
            "回复 /use 2 切换默认实例，#2 内容 定向发送；发 /help 查看模型与会话指令。".into(),
        );
        lines.join("\n")
    }

    /// 尝试从消息开头剥离 `#2` / `@2` / `#project` 显式目标前缀。
    fn extract_target_prefix<'a>(&self, trimmed: &'a str) -> (Option<u32>, &'a str) {
        let Some(rest) = trimmed
            .strip_prefix('#')
            .or_else(|| trimmed.strip_prefix('@'))
        else {
            return (None, trimmed);
        };
        let split_pos = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ':' | '：'))
            .unwrap_or(rest.len());
        let token = &rest[..split_pos];
        if token.is_empty() {
            return (None, trimmed);
        }
        if let SelectorMatch::Found(id) = self.resolve_selector(token) {
            let tail = rest[split_pos..]
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：'))
                .trim();
            return (Some(id), tail);
        }
        (None, trimmed)
    }

    fn resolve_selector(&self, raw: &str) -> SelectorMatch {
        let cleaned = raw.trim().trim_start_matches(['#', '@']);
        if cleaned.is_empty() {
            return SelectorMatch::NotFound;
        }
        if let Ok(num) = cleaned.parse::<u32>() {
            return if self.sessions.contains_key(&num) {
                SelectorMatch::Found(num)
            } else {
                SelectorMatch::NotFound
            };
        }
        let lower = cleaned.to_ascii_lowercase();
        let matches: Vec<u32> = self
            .sessions
            .values()
            .filter(|s| s.project_name.to_ascii_lowercase() == lower)
            .map(|s| s.id)
            .collect();
        match matches.as_slice() {
            [only] => SelectorMatch::Found(*only),
            [] => SelectorMatch::NotFound,
            _ => SelectorMatch::Ambiguous(matches),
        }
    }

    fn resolve_default_target(&self) -> Option<u32> {
        self.active_id
            .filter(|id| self.sessions.contains_key(id))
            .or_else(|| self.most_recently_active_id())
    }

    fn most_recently_active_id(&self) -> Option<u32> {
        self.sessions
            .values()
            .max_by_key(|s| (s.last_active_seq, s.id))
            .map(|s| s.id)
    }

    fn touch_active(&mut self, id: u32) {
        let seq = self.next_seq();
        if let Some(entry) = self.sessions.get_mut(&id) {
            entry.last_active_seq = seq;
            self.active_id = Some(id);
        }
    }

    fn instance_label(&self, id: u32) -> String {
        self.sessions
            .get(&id)
            .map(|s| format!("#{} {}", s.id, s.project_name))
            .unwrap_or_else(|| format!("#{id}"))
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.saturating_add(1);
        self.seq
    }
}

enum SelectorMatch {
    Found(u32),
    Ambiguous(Vec<u32>),
    NotFound,
}

fn is_list_command(trimmed: &str) -> bool {
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "/ls" | "/list" | "/instances" | "/列表" | "/实例"
    )
}

fn strip_use_command(trimmed: &str) -> Option<&str> {
    strip_cmd_prefix(trimmed, "/use").or_else(|| strip_cmd_prefix(trimmed, "/to"))
}

fn strip_cmd_prefix<'a>(trimmed: &'a str, cmd: &str) -> Option<&'a str> {
    let head = trimmed.get(..cmd.len())?;
    if !head.eq_ignore_ascii_case(cmd) {
        return None;
    }
    let rest = &trimmed[cmd.len()..];
    if rest.is_empty() {
        Some("")
    } else if rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_img(tag: &str) -> LoadedImage {
        LoadedImage {
            mime_type: "image/png".into(),
            byte_len: tag.len(),
            base64_data: tag.into(),
            path: None,
        }
    }

    #[test]
    fn routes_to_most_recent_session_and_supports_explicit_target_and_commands() {
        let mut router = SessionRouter::default();
        let id1 = router.register(
            "/tmp/agy-tui".into(),
            "agy-tui".into(),
            None,
            None,
            Some("Gemini 4 Neon".into()),
            InstanceActivity::Idle,
        );
        let id2 = router.register(
            "/tmp/sai".into(),
            "sai".into(),
            None,
            None,
            None,
            InstanceActivity::Idle,
        );
        assert_eq!((id1, id2), (1, 2));

        // 1. #2 推送完回复后成为最近会话，无前缀消息自动路由给 #2
        let out = router.prepare_outbound(id2, OutboundKind::TurnReply, "构建完成");
        assert!(out.starts_with("[#2 sai]\n构建完成"));
        match router.route_inbound("owner", "继续部署".into(), Vec::new()) {
            RouteDecision::DeliverToInstance {
                instance_id, text, ..
            } => {
                assert_eq!(instance_id, 2);
                assert_eq!(text, "继续部署");
            }
            other => panic!("expected deliver to #2, got {other:?}"),
        }

        // 2. #1 显式前缀定向到 #1，且剥离前缀保留原样提示词
        match router.route_inbound("owner", "#1 检查测试".into(), Vec::new()) {
            RouteDecision::DeliverToInstance {
                instance_id, text, ..
            } => {
                assert_eq!(instance_id, 1);
                assert_eq!(text, "检查测试");
            }
            other => panic!("expected deliver to #1, got {other:?}"),
        }

        // 3. /ls 展示在线列表、模型与焦点标记，/use sai 切换默认焦点
        match router.route_inbound("owner", "/ls".into(), Vec::new()) {
            RouteDecision::ReplyUser(list) => {
                assert!(list.contains("* #1 agy-tui [空闲] · Gemini 4 Neon"));
                assert!(list.contains("  #2 sai"));
            }
            other => panic!("expected ReplyUser for /ls, got {other:?}"),
        }
        assert!(matches!(
            router.route_inbound("owner", "/use sai".into(), Vec::new()),
            RouteDecision::ReplyUser(_)
        ));
        match router.route_inbound("owner", "hello".into(), Vec::new()) {
            RouteDecision::DeliverToInstance { instance_id, .. } => assert_eq!(instance_id, 2),
            other => panic!("expected deliver to #2 after /use, got {other:?}"),
        }
    }

    #[test]
    fn guards_ambiguous_permission_cards_and_supports_end_target_override() {
        let mut router = SessionRouter::default();
        let id1 = router.register(
            "/tmp/proj-a".into(),
            "proj-a".into(),
            None,
            None,
            None,
            InstanceActivity::WaitingPermission,
        );
        let id2 = router.register(
            "/tmp/proj-b".into(),
            "proj-b".into(),
            None,
            None,
            None,
            InstanceActivity::Idle,
        );

        // 1. 仅 #1 等待权限卡：即使焦点切到 #2，直接回复 1 也安全路由到唯一等待卡的 #1
        let _ = router.route_inbound("owner", "/use 2".into(), Vec::new());
        match router.route_inbound("owner", "1".into(), Vec::new()) {
            RouteDecision::DeliverToInstance {
                instance_id, text, ..
            } => {
                assert_eq!(instance_id, id1);
                assert_eq!(text, "1");
            }
            other => panic!("expected single waiting card route to #1, got {other:?}"),
        }

        // 1b. 若焦点 #2 正处于文本菜单选择态，回复序号 2 必须留给 #2 而不被 #1 权限卡抢走
        let _ = router.route_inbound("owner", "/use 2".into(), Vec::new());
        router.update_state(
            id2,
            None,
            None,
            None,
            None,
            None,
            InstanceActivity::WaitingDialog,
        );
        match router.route_inbound("owner", "2".into(), Vec::new()) {
            RouteDecision::DeliverToInstance {
                instance_id, text, ..
            } => {
                assert_eq!(instance_id, id2);
                assert_eq!(text, "2");
            }
            other => panic!("expected dialog reply routed to #2, got {other:?}"),
        }

        // 2. 两个实例同时等待卡片：不带编号时拒绝盲投并提示编号
        router.update_state(
            id2,
            None,
            None,
            None,
            None,
            None,
            InstanceActivity::WaitingElicitation,
        );
        match router.route_inbound("owner", "1".into(), Vec::new()) {
            RouteDecision::ReplyUser(msg) => {
                assert!(msg.contains("#1 proj-a"));
                assert!(msg.contains("#2 proj-b"));
            }
            other => panic!("expected conflict warning, got {other:?}"),
        }
        // 带 #2 前缀精准放行给 #2
        match router.route_inbound("owner", "#2 y".into(), Vec::new()) {
            RouteDecision::DeliverToInstance {
                instance_id, text, ..
            } => {
                assert_eq!(instance_id, id2);
                assert_eq!(text, "y");
            }
            other => panic!("expected explicit #2 card reply, got {other:?}"),
        }

        // 3. 发图暂存后使用 `/end #1 看看这张图` 定向提交
        router.update_state(id1, None, None, None, None, None, InstanceActivity::Idle);
        router.update_state(id2, None, None, None, None, None, InstanceActivity::Idle);
        assert!(matches!(
            router.route_inbound("owner", String::new(), vec![fake_img("IMG1")]),
            RouteDecision::ReplyUser(_)
        ));
        // 【微信接入】【身份隔离】另一位发送者不能向主人的暂存图文追加指令或结束暂存
        assert!(matches!(
            router.route_inbound("guest", "访客消息".into(), Vec::new()),
            RouteDecision::DeliverToInstance { text, .. } if text == "访客消息"
        ));
        assert!(matches!(
            router.route_inbound("guest", "/end".into(), Vec::new()),
            RouteDecision::ReplyUser(_)
        ));
        match router.route_inbound("owner", "/end #1 看看这张图".into(), Vec::new()) {
            RouteDecision::DeliverToInstance {
                instance_id,
                text,
                images,
            } => {
                assert_eq!(instance_id, id1);
                assert_eq!(text, "看看这张图");
                assert_eq!(images.len(), 1);
            }
            other => panic!("expected flush to #1, got {other:?}"),
        }
    }
}
