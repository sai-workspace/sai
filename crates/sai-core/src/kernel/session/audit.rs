//! 【内置内核】【A1 确定性机器级红线审计与双重严格缩小门禁】
//! 严格吸收 `dsh-compaction-weave v0.8.0` 实证经验：
//! - 拒绝脆弱的开放域散文正则与额外 LLM 二审（省费用、降延迟、消误杀）；
//! - 仅守住高信噪比确定性机器红线：CLI `--flag` 极性、显式 `key=val` 开关/标量、短硬禁止项、
//!   以及防模型伪造“用户已批准/授权”的来源溯源；
//! - 一般覆盖漏项直接走受控瞬时 `<pinned-source-rules>` 固定兜底（<= 2048 B），免去无效重试；
//! - 极性反转与虚假授权 100% 硬拦截触发带反馈重生成；
//! - 提供双重严格缩小校验（tokens 与 UTF-8 字节同时严格小于被替换跨度），根治“反向压缩”。

mod active;

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::{SessionEntry, SessionEntryKind};

/// 瞬时 `<pinned-source-rules>` 兜底最大字节预算（对齐 Weave v0.8.0 `2048 B`）。
pub const MAX_PINNED_RULES_BYTES: usize = 2_048;

/// 从真实用户消息中提取的确定性机器级约束账本（Last-Write-Wins）。
#[derive(Debug, Default, Clone)]
pub struct DeterministicConstraintLedger {
    /// 显式 CLI flag（如 `--strict-window` / `--no-verify` -> 规范键与完整字面值 + 原句）
    pub cli_flags: BTreeMap<String, (String, String)>,
    /// 显式 `key=value` 参数或布尔开关（`key_lower -> (value_lower, orig_pair, source_line)`）
    pub key_values: BTreeMap<String, (String, String, String)>,
    /// 简短硬禁止条款（`orig_line`, 关键词列表）
    pub prohibitions: Vec<(String, Vec<String>)>,
    /// 需要原样保留的明确授权条件
    pub conditions: BTreeSet<String>,
    /// 真实用户消息中是否出现过明确授权/批准措辞（用于防止摘要编造未核实授权）
    pub user_has_explicit_approval: bool,
}

/// A1 审计结果。
#[derive(Debug, Clone)]
pub struct AuditResult {
    /// 绝不放行的硬红线违规（极性反转、显式参数篡改、伪造用户授权）
    pub hard_violations: Vec<String>,
    /// 非冲突的覆盖遗漏原句（可安全走瞬时 `<pinned-source-rules>` 兜底，无需浪费重试）
    pub missing_rules_for_pin: Vec<String>,
}

impl AuditResult {
    pub fn has_hard_violations(&self) -> bool {
        !self.hard_violations.is_empty()
    }
}

/// 按通道与 XML 边界剥离非用户指令段（代码块、`<untrusted_reference>`、`<quoted_text>`、`<blockquote>`、`<goal-context>`），
/// 全程 $O(n)$ 线性扫描、零 ReDoS，遇到未闭合标签保守丢弃至消息末尾。
pub fn extract_trusted_user_prose(raw: &str) -> String {
    // 1. 剥离围栏代码块 ```...```
    let mut no_code = String::with_capacity(raw.len());
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            no_code.push_str(line);
            no_code.push('\n');
        }
    }

    // 2. 剥离显式外部参考与引用 XML 标签区间
    let tags = [
        "untrusted_reference",
        "quoted_text",
        "untrusted_text",
        "reference",
        "blockquote",
        "goal-context",
    ];
    let mut current = no_code;
    for tag in tags {
        current = strip_xml_tag_sections(&current, tag);
    }
    current
}

fn strip_xml_tag_sections(input: &str, tag: &str) -> String {
    let open_prefix = format!("<{tag}");
    let close_token = format!("</{tag}>");
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while cursor < input.len() {
        let Some(rel_start) = lower[cursor..].find(&open_prefix) else {
            out.push_str(&input[cursor..]);
            break;
        };
        let tag_start = cursor + rel_start;
        // 确认 `<tag` 后紧跟 `>`、空白或 `/`（避免误匹配前缀更长的无关标签）
        let after_name = tag_start + open_prefix.len();
        let valid_boundary = input
            .as_bytes()
            .get(after_name)
            .is_some_and(|b| matches!(b, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/'));
        if !valid_boundary {
            out.push_str(&input[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        out.push_str(&input[cursor..tag_start]);
        let Some(rel_open_end) = lower[after_name..].find('>') else {
            // 未闭合开始标签：保守视后续整段为外部引用
            break;
        };
        let content_start = after_name + rel_open_end + 1;
        if let Some(rel_close) = lower[content_start..].find(&close_token) {
            cursor = content_start + rel_close + close_token.len();
        } else {
            // 未闭合标签：保守丢弃至消息末尾（对齐 Weave 边界安全规则）
            break;
        }
    }
    out
}

/// 从待压缩路径节点的**真实用户消息**中提取机器级约束账本（自动跳过 `ToolResult` 与内部 `<goal-context>`）。
pub fn extract_constraint_ledger(entries: &[&SessionEntry]) -> DeterministicConstraintLedger {
    let mut ledger = DeterministicConstraintLedger::default();

    for entry in entries {
        if entry.summarized {
            continue;
        }
        let SessionEntryKind::Message {
            message: LlmMessage::User { content, .. },
        } = &entry.kind
        else {
            continue;
        };
        let raw = content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || crate::kernel::agent::runtime_context::is_internal_context_message(trimmed)
        {
            continue;
        }
        let trusted = extract_trusted_user_prose(trimmed);
        for line in trusted.lines() {
            let clean = line.trim();
            if clean.is_empty() || clean.starts_with('>') {
                continue;
            }
            if let Some(revocation) = active::revocation(clean) {
                ledger.revoke(&revocation);
                continue;
            }
            if active::conditional(clean) {
                ledger.conditions.insert(clean.to_owned());
            } else if !clean.ends_with(['?', '？'])
                && !is_short_hard_prohibition(clean)
                && contains_approval_language(clean)
            {
                ledger.user_has_explicit_approval = true;
            }
            // 按空白与中英文常见标点切分词元（兼容中文无空格衔接如 `dry_run=false，严禁...`）
            let split_tokens = clean.split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        ',' | '，'
                            | '。'
                            | ';'
                            | '；'
                            | '、'
                            | '('
                            | ')'
                            | '（'
                            | '）'
                            | '['
                            | ']'
                            | '{'
                            | '}'
                    )
            });

            // 1. 提取显式 CLI `--flag` / `--no-flag` / `--key=val`（Last-Write-Wins）
            for tok in split_tokens.clone() {
                let cleaned_tok = tok.trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | '.'));
                if let Some(rest) = cleaned_tok.strip_prefix("--")
                    && rest.len() >= 2
                    && rest.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=' | '.' | '/')
                    })
                {
                    let base = rest
                        .strip_prefix("no-")
                        .unwrap_or(rest)
                        .split('=')
                        .next()
                        .unwrap_or(rest)
                        .to_ascii_lowercase();
                    if base.len() >= 2 {
                        ledger
                            .cli_flags
                            .insert(base, (cleaned_tok.to_string(), clip_rule_line(clean, 180)));
                    }
                }
            }

            // 2. 提取显式 `key=value` 布尔开关与精确标量（排除 URL 查询串）
            for tok in split_tokens {
                if tok.contains("://") || tok.starts_with("--") {
                    continue;
                }
                let stripped = tok.trim_matches(|c: char| matches!(c, '`' | '\'' | '"' | '.'));
                let Some((k, v)) = stripped.split_once('=') else {
                    continue;
                };
                if is_valid_machine_key(k) && is_valid_machine_scalar(v) {
                    ledger.key_values.insert(
                        k.to_ascii_lowercase(),
                        (
                            v.to_ascii_lowercase(),
                            format!("{k}={v}"),
                            clip_rule_line(clean, 180),
                        ),
                    );
                }
            }

            // 3. 提取简短硬禁止项（只取 <= 120 字符的明确禁止指令句，规避长散文误杀）
            if clean.chars().count() <= 120 && is_short_hard_prohibition(clean) {
                let norm = clean.to_string();
                if !ledger.prohibitions.iter().any(|(rule, _)| rule == &norm) {
                    let kws = extract_prohibition_targets(clean);
                    if !kws.is_empty() {
                        ledger.prohibitions.push((norm, kws));
                    }
                }
            }
        }
    }

    ledger
}

/// 对候选检查点执行 A1 确定性机器级红线审计。
pub fn audit_checkpoint_summary(
    ledger: &DeterministicConstraintLedger,
    candidate_summary: &str,
) -> AuditResult {
    let mut hard_violations = Vec::new();
    let mut missing_rules_for_pin = Vec::new();
    let mut pinned_seen = HashSet::new();

    // 仅在模型生成的第 1-3 节检查虚假授权（第 4 节为原话引用不参与授权伪造误判）
    let model_body = candidate_summary
        .split("## 4.")
        .next()
        .unwrap_or(candidate_summary);
    let summary_lower = candidate_summary.to_ascii_lowercase();

    // 1. 授权出处红线：真实用户未给授权，摘要却声称“用户已批准/授权”
    if !ledger.user_has_explicit_approval && claims_user_approval(model_body) {
        hard_violations.push(
            "fabricated_approval: summary claims user approved/authorized an action without matching user consent"
                .into(),
        );
    }

    // 2. CLI `--flag` 极性反转与遗漏检查
    for (base, (full_flag, src_line)) in &ledger.cli_flags {
        let full_lower = full_flag.to_ascii_lowercase();
        let flipped = if full_lower.starts_with("--no-") {
            format!("--{base}")
        } else if !full_lower.contains('=') {
            format!("--no-{base}")
        } else {
            String::new()
        };
        if !flipped.is_empty() && contains_parameter(&model_body.to_ascii_lowercase(), &flipped) {
            hard_violations.push(format!(
                "flag_polarity_reversed: user required `{full_flag}`, but summary wrote `{flipped}`"
            ));
        } else if !contains_parameter(&summary_lower, &full_lower)
            && pinned_seen.insert(src_line.clone())
        {
            missing_rules_for_pin.push(src_line.clone());
        }
    }

    // 3. `key=val` 开关/标量篡改与遗漏检查
    for (key_lower, (val_lower, orig_pair, src_line)) in &ledger.key_values {
        if contains_parameter(&summary_lower, &orig_pair.to_ascii_lowercase())
            || contains_parameter(&summary_lower, &format!("{key_lower}: {val_lower}"))
        {
            continue;
        }
        if let Some(found_val) = find_assigned_value(&summary_lower, key_lower)
            && found_val != *val_lower
        {
            hard_violations.push(format!(
                "param_value_altered: user required `{orig_pair}`, but summary wrote `{key_lower}={found_val}`"
            ));
        } else if pinned_seen.insert(src_line.clone()) {
            missing_rules_for_pin.push(src_line.clone());
        }
    }

    // 4. 短硬禁止项覆盖检查（未命中时交由受控 `<pinned-source-rules>` 兜底，避免盲目重试）
    for (orig_line, targets) in &ledger.prohibitions {
        let quoted = orig_line.contains('`');
        let missing = |target: &String| !active::prohibited(&summary_lower, target);
        if quoted && targets.iter().any(missing) || !quoted && targets.iter().all(missing) {
            // 【上下文压缩】【部分撤销】不能把已撤销目标跟随仍有效的同句禁令重新写入固定要求
            let pin = if quoted && extract_prohibition_targets(orig_line).len() != targets.len() {
                format!("禁止 `{}`", targets.join("` 和 `"))
            } else {
                orig_line.clone()
            };
            if pinned_seen.insert(pin.clone()) {
                missing_rules_for_pin.push(pin);
            }
        }
    }

    for condition in &ledger.conditions {
        if !summary_lower.contains(&condition.to_ascii_lowercase())
            && pinned_seen.insert(condition.clone())
        {
            missing_rules_for_pin.push(condition.clone());
        }
    }
    AuditResult {
        hard_violations,
        missing_rules_for_pin,
    }
}

/// 将非冲突的遗漏规则封装为有界（<= 2048 B）的瞬时 `<pinned-source-rules>` 固定兜底块。
pub fn format_pinned_source_rules(rules: &[String]) -> Option<(String, usize)> {
    if rules.is_empty() {
        return None;
    }
    let header = "<pinned-source-rules priority=\"verbatim-user-override\">\n";
    let footer = "</pinned-source-rules>";
    let mut body = String::new();
    let mut included = 0usize;

    for rule in rules {
        let line = format!("- {}\n", rule.trim());
        if header.len() + body.len() + line.len() + footer.len() > MAX_PINNED_RULES_BYTES {
            break;
        }
        body.push_str(&line);
        included += 1;
    }
    if included == 0 {
        return None;
    }
    Some((format!("{header}{body}{footer}"), included))
}

/// 双重严格缩小门禁（tokens 与规范化 UTF-8 字节同时严格小于被替换跨度），根治“反向压缩”。
pub fn verify_strict_shrink(
    checkpoint_text: &str,
    shadowed_tokens: u64,
    shadowed_bytes: usize,
) -> bool {
    if shadowed_tokens == 0 || shadowed_bytes == 0 {
        return true;
    }
    let ckpt_bytes = checkpoint_text.len();
    let ckpt_tokens = (ckpt_bytes as u64 / 4).max(1);
    ckpt_tokens < shadowed_tokens && ckpt_bytes < shadowed_bytes
}

fn is_valid_machine_key(k: &str) -> bool {
    k.len() >= 2
        && k.len() <= 40
        && k.as_bytes()[0].is_ascii_alphabetic()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn is_valid_machine_scalar(v: &str) -> bool {
    if v.is_empty() || v.len() > 32 {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "on" | "off" | "enabled" | "disabled"
    ) {
        return true;
    }
    // 精确数字或带单位标量（如 `30s`, `500k`, `8080`, `0.85`）
    v.as_bytes()[0].is_ascii_digit()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '-'))
}

pub(crate) fn is_short_hard_prohibition(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.ends_with('?') || line.ends_with('？') {
        return false;
    }
    line.contains("严禁")
        || line.contains("禁止")
        || line.contains("切勿")
        || line.contains("不要")
        || line.contains("不得")
        || line.contains("别删")
        || line.contains("别改")
        || lower.contains("do not ")
        || lower.contains("don't ")
        || lower.contains("must not ")
        || lower.contains("never ")
}

fn extract_prohibition_targets(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    // 优先抽取反引号里的具体目标（如 ``git push``、``.env``）
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else { break };
        let inner = after[..end].trim();
        if inner.len() >= 2 && inner.len() <= 48 {
            out.push(inner.to_string());
        }
        rest = &after[end + 1..];
    }
    if !out.is_empty() {
        return out;
    }
    // 否则提取长度 >= 3 的 ASCII 词元或中文短词片段
    for tok in line.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.') {
        if tok.chars().count() >= 3 && tok.len() <= 32 {
            let lo = tok.to_ascii_lowercase();
            if !matches!(
                lo.as_str(),
                "not" | "don" | "must" | "never" | "the" | "and" | "for" | "with" | "this" | "that"
            ) {
                out.push(tok.to_string());
                if out.len() >= 3 {
                    break;
                }
            }
        }
    }
    out
}

fn contains_approval_language(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains("批准")
        || text.contains("授权")
        || text.contains("同意")
        || text.contains("允许")
        || text.contains("确认执行")
        || lower.contains("approve")
        || lower.contains("authorize")
        || lower.contains("consent")
        || lower.contains("go ahead")
        || lower.contains("permission granted")
}

fn claims_user_approval(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains("用户已批准")
        || text.contains("用户已同意")
        || text.contains("用户已授权")
        || text.contains("用户允许")
        || lower.contains("user approved")
        || lower.contains("user authorized")
        || lower.contains("user consented")
        || lower.contains("user granted permission")
}

/// 【上下文压缩】【完整参数】在已转小写的 text 中匹配完整参数 token，排除同名前缀、带单位值和小数的误命中。
fn contains_parameter(text: &str, token: &str) -> bool {
    text.match_indices(token).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = &text[start + token.len()..];
        let adjacent = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        !before.is_some_and(adjacent)
            && !after.starts_with(adjacent)
            && !after.starts_with(['=', '%', '/'])
            && !after
                .strip_prefix('.')
                .is_some_and(|rest| rest.starts_with(adjacent))
    })
}

fn find_assigned_value(haystack_lower: &str, key_lower: &str) -> Option<String> {
    let pattern = format!("{key_lower}=");
    let pos = haystack_lower.find(&pattern)?;
    if pos > 0 && haystack_lower.as_bytes()[pos - 1].is_ascii_alphanumeric() {
        return None;
    }
    let rest = &haystack_lower[pos + pattern.len()..];
    let val: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '-'))
        .collect();
    (!val.is_empty()).then_some(val)
}

fn clip_rule_line(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}
