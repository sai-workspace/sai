//! 【微信接入】【权限卡与提问卡适配】将 ACP 权限审批请求与 `elicitation/create` 表单转为易读微信文本，
//! 并解析用户在微信端的序号、文本、多选、自定义补充与取消回复，还原标准 ACP 应答载荷。

use serde_json::{Value, json};

use crate::acp::{ElicitationField, ElicitationFieldKind, PermissionRequest};
use crate::app::ElicitationState;

/// 解析微信端对权限卡回复后的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum PermissionReply {
    /// 命中某个有效选项（含 option_id 与可读名称）
    Answered {
        option_id: Option<String>,
        label: String,
    },
    /// 无法识别输入，提示用户重新回复
    Invalid(String),
}

/// 解析微信端对提问卡回复后的结果。
#[derive(Debug)]
pub enum ElicitationReply {
    /// 全部必填题已完成并校验通过，可提交标准 ACP `accept` 响应
    Submit { content: Value, summary: String },
    /// 用户取消本次提问，提交标准 ACP `cancel` 响应
    Cancel,
    /// 多题逐题作答模式下已记录当前题，推进并向微信推送下一题提示
    NextPrompt(String),
    /// 校验未通过或输入无法识别，向微信返回纠错提示并保持卡片等待
    Invalid(String),
}

/// 【微信接入】【渲染权限卡】将 `PermissionRequest` 格式化为清晰紧凑的微信文本卡片。
///
/// 参数:
/// - `req`: ACP 权限请求
///
/// 返回:
/// - 可直接通过微信发送的文本内容
#[allow(dead_code)]
pub fn format_permission_card(req: &PermissionRequest) -> String {
    format_permission_card_with_source(req, None)
}

/// 【微信接入】【渲染带来源与审计归因的权限卡】支持附加后台会话/Worker 来源标签与
/// Jev 审计超时/降级说明，帮助用户在微信端快速判断审批背景。
///
/// 参数:
/// - `req`: ACP 权限请求
/// - `source_label`: 可选来源标识（前台主会话为 `None`，后台会话或 Worker 传入可读名称）
///
/// 返回:
/// - 可直接通过微信发送的文本内容
pub fn format_permission_card_with_source(
    req: &PermissionRequest,
    source_label: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    let prefix = req
        .audit_escalation
        .as_ref()
        .map_or("[权限确认]", |esc| esc.kind.wechat_prefix());
    lines.push(format!("{prefix} {}", req.title.trim()));
    if let Some(src) = source_label.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("来源: {src}"));
    }
    if let Some(esc) = &req.audit_escalation {
        lines.push(format!("审计: {}", esc.summary.trim()));
    }
    if !req.kind.trim().is_empty() {
        lines.push(format!("类型: {}", req.kind.trim()));
    }
    if let Some(detail) = summarize_raw_input(req.raw_input.as_ref()) {
        lines.push(format!("详情: {detail}"));
    }
    lines.push(String::new());
    lines.push("请回复序号选择（或回复 y 允许 / n 拒绝）:".to_string());
    for (idx, opt) in req.options.iter().enumerate() {
        lines.push(format!("{}. {}", idx + 1, opt.name));
    }
    lines.join("\n")
}

/// 【微信接入】【解析权限卡回复】兼容序号 `1..=N`、`y/n/允许/拒绝` 以及选项 ID/名称匹配。
///
/// 参数:
/// - `req`: 当前待审批的权限请求
/// - `reply`: 用户在微信中回复的原始文本
///
/// 返回:
/// - `PermissionReply::Answered` 或 `PermissionReply::Invalid`
pub fn parse_permission_reply(req: &PermissionRequest, reply: &str) -> PermissionReply {
    let trimmed = reply.trim();
    if trimmed.is_empty() {
        return PermissionReply::Invalid("回复不能为空，请回复序号或 y / n。".into());
    }

    // 1. 优先匹配 1-based 序号
    if let Ok(num) = trimmed.parse::<usize>()
        && num >= 1
        && num <= req.options.len()
    {
        let opt = &req.options[num - 1];
        return PermissionReply::Answered {
            option_id: Some(opt.option_id.clone()),
            label: opt.name.clone(),
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    // 2. 匹配快捷同意语义（与 TUI `y` 键规则一致）
    if matches!(
        lower.as_str(),
        "y" | "yes" | "ok" | "allow" | "approve" | "允许" | "同意" | "确认" | "批准"
    ) {
        let picked = req
            .options
            .iter()
            .find(|o| o.kind.to_ascii_lowercase().contains("allow"))
            .or_else(|| req.options.first());
        return match picked {
            Some(opt) => PermissionReply::Answered {
                option_id: Some(opt.option_id.clone()),
                label: opt.name.clone(),
            },
            None => PermissionReply::Answered {
                option_id: None,
                label: "已确认".into(),
            },
        };
    }

    // 3. 匹配快捷拒绝/取消语义（与 TUI `n` / `Esc` 键规则一致）
    if matches!(
        lower.as_str(),
        "n" | "no" | "reject" | "deny" | "cancel" | "/cancel" | "拒绝" | "不同意" | "取消"
    ) {
        let picked = req
            .options
            .iter()
            .find(|o| o.kind.to_ascii_lowercase().contains("reject"));
        return PermissionReply::Answered {
            option_id: picked.map(|o| o.option_id.clone()),
            label: picked.map_or_else(|| "已拒绝".into(), |o| o.name.clone()),
        };
    }

    // 4. 精确匹配 option_id 或选项名称（大小写不敏感）
    if let Some(opt) = req
        .options
        .iter()
        .find(|o| o.option_id.eq_ignore_ascii_case(trimmed) || o.name.eq_ignore_ascii_case(trimmed))
    {
        return PermissionReply::Answered {
            option_id: Some(opt.option_id.clone()),
            label: opt.name.clone(),
        };
    }

    let max = req.options.len().max(1);
    PermissionReply::Invalid(format!(
        "未识别选项「{trimmed}」，请回复 1~{max}、y（允许）或 n（拒绝）。"
    ))
}

/// 【微信接入】【渲染提问卡】将 `ElicitationState` 格式化为微信可读问题列表与作答指引。
///
/// 参数:
/// - `state`: 当前活跃的提问表单状态
///
/// 返回:
/// - 推送给微信用户的文本消息
pub fn format_elicitation_card(state: &ElicitationState) -> String {
    let req = &state.req;
    let mut lines = Vec::new();
    // 1. URL 确认模式或无字段确认卡
    if req.mode == "url" || req.fields.is_empty() {
        lines.push(format!("[确认请求] {}", req.message.trim()));
        if let Some(url) = &req.url
            && !url.trim().is_empty()
        {
            lines.push(format!("链接: {}", url.trim()));
        }
        lines.push("回复 y 确认继续，回复 n 或 /cancel 取消。".to_string());
        return lines.join("\n");
    }

    // 2. 单题表单：直接展示问题与选项
    if req.fields.len() == 1 {
        let field = &req.fields[0];
        let heading = if !field.title.trim().is_empty() {
            field.title.trim()
        } else {
            req.message.trim()
        };
        lines.push(format!("[提问] {heading}"));
        append_field_body(&mut lines, field);
        lines.push(field_reply_hint(field));
        return lines.join("\n");
    }

    // 3. 多题表单：列出全部题目，同时支持一次多行作答或逐题回复
    if !req.message.trim().is_empty() {
        lines.push(format!(
            "[提问（共 {} 题）] {}",
            req.fields.len(),
            req.message.trim()
        ));
    } else {
        lines.push(format!("[提问（共 {} 题）]", req.fields.len()));
    }
    for (idx, field) in req.fields.iter().enumerate() {
        lines.push(String::new());
        let title = if field.title.trim().is_empty() {
            field.key.as_str()
        } else {
            field.title.trim()
        };
        lines.push(format!("Q{}. {title}", idx + 1));
        append_field_body(&mut lines, field);
    }
    lines.push(String::new());
    lines.push(format!(
        "可按行一次回复全部答案（第1行对应Q1，以此类推），或先直接回复 Q{} 的答案逐题作答；回复 /cancel 取消。",
        state.active_field + 1
    ));
    lines.join("\n")
}

/// 【微信接入】【解析提问卡回复】根据当前表单结构将微信回复填入 `ElicitationState` 并校验取值。
///
/// 参数:
/// - `state`: 可变提问表单状态（解析成功后会更新字段答案与当前题索引）
/// - `reply`: 用户在微信中回复的原始文本
///
/// 返回:
/// - `Submit` / `Cancel` / `NextPrompt` / `Invalid`
pub fn apply_elicitation_reply(state: &mut ElicitationState, reply: &str) -> ElicitationReply {
    let trimmed = reply.trim();
    if trimmed.is_empty() {
        return ElicitationReply::Invalid(
            "回复不能为空，请重新输入答案或回复 /cancel 取消。".into(),
        );
    }
    if is_cancel_text(trimmed) {
        return ElicitationReply::Cancel;
    }

    // 1. URL / 无字段确认卡
    if state.req.mode == "url" || state.req.fields.is_empty() {
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "y" | "yes" | "ok" | "accept" | "确认" | "同意" | "继续"
        ) {
            return ElicitationReply::Submit {
                content: json!({}),
                summary: "已确认".into(),
            };
        }
        if matches!(lower.as_str(), "n" | "no" | "拒绝") {
            return ElicitationReply::Cancel;
        }
        return ElicitationReply::Invalid("请回复 y 确认继续，或回复 n / /cancel 取消。".into());
    }

    // 2. 多题一次性回复：检测多行输入（行数等于题目数，或使用 `Q1:` / `1:` 前缀标注多题）
    if state.req.fields.len() > 1 {
        let non_empty_lines: Vec<&str> = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if non_empty_lines.len() == state.req.fields.len() {
            for (idx, line) in non_empty_lines.iter().enumerate() {
                let cleaned = strip_question_prefix(line, idx + 1);
                if let Err(err) = apply_single_field_reply(state, idx, cleaned) {
                    return ElicitationReply::Invalid(format!("Q{} {err}", idx + 1));
                }
            }
            return finalize_elicitation(state);
        }
    }

    // 3. 单题或多题逐题作答模式
    let active = state.active_field.min(state.req.fields.len() - 1);
    if let Err(err) = apply_single_field_reply(state, active, trimmed) {
        return ElicitationReply::Invalid(err);
    }

    // 4. 若仍有未作答的下一题，推进焦点并提示下一题
    if let Some(next_idx) = (active + 1..state.req.fields.len())
        .chain(0..active)
        .find(|&i| !state.is_field_answered(i))
    {
        state.active_field = next_idx;
        let next_field = &state.req.fields[next_idx];
        let mut prompt_lines = vec![format!(
            "已记录 Q{}，请继续回答 Q{}: {}",
            active + 1,
            next_idx + 1,
            if next_field.title.trim().is_empty() {
                next_field.key.as_str()
            } else {
                next_field.title.trim()
            }
        )];
        append_field_body(&mut prompt_lines, next_field);
        prompt_lines.push(field_reply_hint(next_field));
        return ElicitationReply::NextPrompt(prompt_lines.join("\n"));
    }

    finalize_elicitation(state)
}

fn finalize_elicitation(state: &ElicitationState) -> ElicitationReply {
    match state.build_content() {
        Ok(content) => ElicitationReply::Submit {
            content,
            summary: format!("已提交提问回复（{} 项）", state.req.fields.len()),
        },
        Err(err) => ElicitationReply::Invalid(err),
    }
}

fn apply_single_field_reply(
    state: &mut ElicitationState,
    idx: usize,
    raw: &str,
) -> Result<(), String> {
    let field = &state.req.fields[idx];
    let ans = &mut state.answers[idx];
    let trimmed = raw.trim();
    match &field.kind {
        ElicitationFieldKind::SingleSelect(opts) => {
            ans.selected_idx = None;
            ans.text.clear();
            // 1. 支持 `序号: 自定义说明`（常用于选中 Other 并同时提供文本）
            let (head, tail) = split_index_and_note(trimmed);
            if let Ok(num) = head.parse::<usize>()
                && num >= 1
                && num <= opts.len()
            {
                let picked_idx = num - 1;
                ans.selected_idx = Some(picked_idx);
                if let Some(note) = tail
                    && field.other_key.is_some()
                {
                    ans.text = note.to_string();
                } else if field.other_key.is_some()
                    && opts[picked_idx].value.eq_ignore_ascii_case("other")
                {
                    return Err(
                        "选择了自定义项，请直接回复你的自定义内容（或格式：序号: 自定义内容）。"
                            .into(),
                    );
                }
                return Ok(());
            }
            // 2. 精确匹配选项 value 或 label
            if let Some(pos) = opts.iter().position(|o| {
                o.value.eq_ignore_ascii_case(trimmed) || o.label.eq_ignore_ascii_case(trimmed)
            }) {
                ans.selected_idx = Some(pos);
                return Ok(());
            }
            // 3. 若支持自由补充（other_key），任意非空文本视为自定义答案
            if field.other_key.is_some() {
                ans.text = trimmed.to_string();
                ans.selected_idx = opts
                    .iter()
                    .position(|o| o.value.eq_ignore_ascii_case("other"));
                return Ok(());
            }
            Err(format!("请输入 1~{} 的有效序号。", opts.len()))
        }
        ElicitationFieldKind::MultiSelect { options, .. } => {
            ans.checked.fill(false);
            ans.text.clear();
            let tokens = split_multi_tokens(trimmed);
            let mut free_parts = Vec::new();
            for tok in tokens {
                if let Ok(num) = tok.parse::<usize>()
                    && num >= 1
                    && num <= options.len()
                {
                    ans.checked[num - 1] = true;
                } else if let Some(pos) = options.iter().position(|o| {
                    o.value.eq_ignore_ascii_case(tok) || o.label.eq_ignore_ascii_case(tok)
                }) {
                    ans.checked[pos] = true;
                } else {
                    free_parts.push(tok);
                }
            }
            if !free_parts.is_empty() {
                if field.other_key.is_some() {
                    ans.text = free_parts.join(" ");
                } else {
                    return Err(format!(
                        "包含未识别选项「{}」，请回复 1~{} 的序号（多选用逗号或空格分隔）。",
                        free_parts.join(" "),
                        options.len()
                    ));
                }
            }
            if !ans.checked.iter().any(|&c| c) && ans.text.trim().is_empty() {
                return Err(format!("请至少选择 1 项（1~{}）。", options.len()));
            }
            Ok(())
        }
        ElicitationFieldKind::Boolean { .. } => {
            let lower = trimmed.to_ascii_lowercase();
            match lower.as_str() {
                "1" | "y" | "yes" | "true" | "是" => {
                    ans.bool_val = true;
                    Ok(())
                }
                "2" | "n" | "no" | "false" | "否" => {
                    ans.bool_val = false;
                    Ok(())
                }
                _ => Err("请回复 1/是 或 2/否。".into()),
            }
        }
        ElicitationFieldKind::Text { .. } => {
            ans.text = trimmed.to_string();
            Ok(())
        }
        ElicitationFieldKind::Number { integer, .. } => {
            if *integer {
                trimmed
                    .parse::<i64>()
                    .map_err(|_| "请输入有效的整数。".to_string())?;
            } else {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| "请输入有效的数字。".to_string())?;
            }
            ans.text = trimmed.to_string();
            Ok(())
        }
    }
}

fn append_field_body(lines: &mut Vec<String>, field: &ElicitationField) {
    if !field.description.trim().is_empty() {
        lines.push(field.description.trim().to_string());
    }
    match &field.kind {
        ElicitationFieldKind::SingleSelect(opts)
        | ElicitationFieldKind::MultiSelect { options: opts, .. } => {
            for (i, opt) in opts.iter().enumerate() {
                if opt.description.trim().is_empty() {
                    lines.push(format!("{}. {}", i + 1, opt.label));
                } else {
                    lines.push(format!(
                        "{}. {} - {}",
                        i + 1,
                        opt.label,
                        opt.description.trim()
                    ));
                }
            }
            if field.other_key.is_some()
                && !opts.iter().any(|o| o.value.eq_ignore_ascii_case("other"))
            {
                let lbl = if field.other_title.trim().is_empty() {
                    "自定义回复"
                } else {
                    field.other_title.trim()
                };
                lines.push(format!("(支持直接回复自定义内容: {lbl})"));
            }
        }
        ElicitationFieldKind::Boolean { .. } => {
            lines.push("1. 是 (true)".to_string());
            lines.push("2. 否 (false)".to_string());
        }
        ElicitationFieldKind::Text { default } => {
            if !default.trim().is_empty() {
                lines.push(format!("默认值: {}", default.trim()));
            }
        }
        ElicitationFieldKind::Number { integer, default } => {
            let kind = if *integer { "整数" } else { "数字" };
            if default.trim().is_empty() {
                lines.push(format!("类型: {kind}"));
            } else {
                lines.push(format!("类型: {kind}（默认 {}）", default.trim()));
            }
        }
    }
}

fn field_reply_hint(field: &ElicitationField) -> String {
    match &field.kind {
        ElicitationFieldKind::SingleSelect(_) => {
            if field.other_key.is_some() {
                "回复序号选择，或直接回复自定义内容；回复 /cancel 取消。".into()
            } else {
                "回复序号选择；回复 /cancel 取消。".into()
            }
        }
        ElicitationFieldKind::MultiSelect { .. } => {
            if field.other_key.is_some() {
                "多选请用逗号或空格分隔序号（如 1,3），也可附带自定义内容；回复 /cancel 取消。"
                    .into()
            } else {
                "多选请用逗号或空格分隔序号（如 1,3）；回复 /cancel 取消。".into()
            }
        }
        ElicitationFieldKind::Boolean { .. } => "回复 1/是 或 2/否；回复 /cancel 取消。".into(),
        ElicitationFieldKind::Text { .. } => "直接回复文本内容；回复 /cancel 取消。".into(),
        ElicitationFieldKind::Number { integer, .. } => {
            if *integer {
                "直接回复整数；回复 /cancel 取消。".into()
            } else {
                "直接回复数字；回复 /cancel 取消。".into()
            }
        }
    }
}

fn summarize_raw_input(raw: Option<&Value>) -> Option<String> {
    let val = raw?;
    let picked = val
        .get("CommandLine")
        .or_else(|| val.get("command"))
        .or_else(|| val.get("Path"))
        .or_else(|| val.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let clipped: String = picked.chars().take(240).collect();
    Some(clipped)
}

fn is_cancel_text(trimmed: &str) -> bool {
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "/cancel" | "cancel" | "取消"
    )
}

fn split_index_and_note(raw: &str) -> (&str, Option<&str>) {
    for sep in [':', '：'] {
        if let Some((a, b)) = raw.split_once(sep) {
            let head = a.trim();
            let tail = b.trim();
            if head.chars().all(|c| c.is_ascii_digit()) && !head.is_empty() {
                return (head, (!tail.is_empty()).then_some(tail));
            }
        }
    }
    (raw, None)
}

fn strip_question_prefix(line: &str, q_num: usize) -> &str {
    let prefixes = [
        format!("Q{q_num}:"),
        format!("Q{q_num}："),
        format!("q{q_num}:"),
        format!("q{q_num}："),
        format!("{q_num}:"),
        format!("{q_num}："),
        format!("{q_num}."),
    ];
    for p in prefixes {
        if let Some(rest) = line.strip_prefix(&p) {
            return rest.trim();
        }
    }
    line
}

fn split_multi_tokens(raw: &str) -> Vec<&str> {
    raw.split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；') || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{ElicitationOption, ElicitationRequest, PermissionOption};

    #[test]
    fn formats_and_parses_permission_card_replies() {
        let req = PermissionRequest {
            rpc_id: json!(1),
            session_id: "s1".into(),
            tool_call_id: "tc1".into(),
            title: "运行 cargo test".into(),
            kind: "execute".into(),
            raw_input: Some(json!({ "CommandLine": "cargo test" })),
            options: vec![
                PermissionOption {
                    option_id: "allow_once".into(),
                    name: "仅本次允许".into(),
                    kind: "allow_once".into(),
                },
                PermissionOption {
                    option_id: "reject_once".into(),
                    name: "拒绝".into(),
                    kind: "reject_once".into(),
                },
            ],
            audit_escalation: None,
        };
        let card = format_permission_card(&req);
        assert!(card.contains("[权限确认] 运行 cargo test"));
        assert!(card.contains("1. 仅本次允许"));
        assert!(card.contains("2. 拒绝"));

        assert_eq!(
            parse_permission_reply(&req, "1"),
            PermissionReply::Answered {
                option_id: Some("allow_once".into()),
                label: "仅本次允许".into(),
            }
        );
        assert_eq!(
            parse_permission_reply(&req, "y"),
            PermissionReply::Answered {
                option_id: Some("allow_once".into()),
                label: "仅本次允许".into(),
            }
        );
        assert_eq!(
            parse_permission_reply(&req, "拒绝"),
            PermissionReply::Answered {
                option_id: Some("reject_once".into()),
                label: "拒绝".into(),
            }
        );
        assert!(matches!(
            parse_permission_reply(&req, "99"),
            PermissionReply::Invalid(_)
        ));
    }

    #[test]
    fn formats_and_parses_single_multi_and_other_elicitation_cards() {
        let req = ElicitationRequest {
            rpc_id: json!(2),
            session_id: "s1".into(),
            elicitation_id: "e1".into(),
            mode: "form".into(),
            message: "请选择方案".into(),
            url: None,
            fields: vec![
                ElicitationField {
                    key: "q0".into(),
                    title: "目标环境".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::SingleSelect(vec![
                        ElicitationOption {
                            value: "dev".into(),
                            label: "开发环境".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "other".into(),
                            label: "其他".into(),
                            description: String::new(),
                        },
                    ]),
                    other_key: Some("q0_other".into()),
                    other_title: "其他环境".into(),
                },
                ElicitationField {
                    key: "q1".into(),
                    title: "需要的功能".into(),
                    description: String::new(),
                    required: true,
                    kind: ElicitationFieldKind::MultiSelect {
                        options: vec![
                            ElicitationOption {
                                value: "qr".into(),
                                label: "二维码".into(),
                                description: String::new(),
                            },
                            ElicitationOption {
                                value: "file".into(),
                                label: "发文件".into(),
                                description: String::new(),
                            },
                        ],
                        min_items: Some(1),
                        max_items: None,
                    },
                    other_key: None,
                    other_title: String::new(),
                },
            ],
        };

        let mut state = ElicitationState::new(req);
        let card = format_elicitation_card(&state);
        assert!(card.contains("Q1. 目标环境"));
        assert!(card.contains("Q2. 需要的功能"));

        // 1. 逐题回答：Q1 直接填自定义文本触发 other + q0_other
        match apply_elicitation_reply(&mut state, "灰度环境") {
            ElicitationReply::NextPrompt(next) => assert!(next.contains("Q2")),
            other => panic!("expected NextPrompt, got {other:?}"),
        }
        // 2. Q2 多选 1,2 并最终提交
        match apply_elicitation_reply(&mut state, "1, 2") {
            ElicitationReply::Submit { content, .. } => {
                assert_eq!(content["q0"], json!("other"));
                assert_eq!(content["q0_other"], json!("灰度环境"));
                assert_eq!(content["q1"], json!(["qr", "file"]));
            }
            other => panic!("expected Submit, got {other:?}"),
        }
    }
}
