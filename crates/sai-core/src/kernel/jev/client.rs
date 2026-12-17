//! 【内置内核】【Jev System One 评估客户端与分布校验】封装 `JevEvaluator` 异步抽象、
//! 生产 HTTP 实现 `HttpJevClient`、Noul 批量编码解码以及 Choice 严格概率分布校验。

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::config::JevConnection;

/// 概率分布总和校验容差。
const SUM_TOLERANCE: f64 = 0.001;

/// 异步评估 Future 别名。
pub type JevFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 单个 Noul 是/否概率评估问题。
#[derive(Debug, Clone)]
pub struct NoulQuestion {
    /// 问题指令（字符串或结构化 JSON 对象）
    pub instructions: Value,
    /// 回答为 `true` 时的判定标准
    pub criteria_true: String,
    /// 回答为 `false` 时的判定标准
    pub criteria_false: String,
}

/// System One 接口响应体。
#[derive(Debug, Default, Clone, Deserialize)]
pub struct SystemOneReply {
    /// 实际执行的 Jev 模型版本
    #[serde(default)]
    #[allow(dead_code)]
    pub model: Option<String>,
    /// 以问题 ID 为键的原始答案映射
    #[serde(default)]
    pub answers: Map<String, Value>,
}

/// 通过完整性校验的 Choice 结构化裁决结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceVerdict {
    /// 选中的标签
    pub choice: String,
    /// 选中标签的概率
    pub probability: f64,
    /// 模型给出的整体置信度
    pub confidence: f64,
}

/// 统一 Jev System One 评估客户端抽象（生产使用 `HttpJevClient`，单测可注入无网桩实现）。
pub trait JevEvaluator: Send + Sync {
    /// 发送一次 System One 批量评估请求并返回原始答案。
    ///
    /// 参数:
    /// - `state`: 全部问题共享的结构化判断依据
    /// - `questions`: 以问题 ID 为键的问题定义映射
    /// - `timeout`: 本次评估允许的最大超时时长
    ///
    /// 返回:
    /// - `Result<SystemOneReply>`
    fn evaluate<'a>(
        &'a self,
        state: &'a Value,
        questions: Map<String, Value>,
        timeout: Duration,
    ) -> JevFuture<'a, Result<SystemOneReply>>;
}

/// 生产环境基于 `reqwest` 的 TypeSafe System One 客户端。
#[derive(Clone)]
pub struct HttpJevClient {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
}

impl HttpJevClient {
    /// 根据已解析连接信息构造 HTTP 客户端实例。
    ///
    /// 参数:
    /// - `connection`: 包含规范地址、模型名与密钥的连接信息
    ///
    /// 返回:
    /// - 构造完成返回 `Ok(HttpJevClient)`
    pub fn new(connection: &JevConnection) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .build()
            .context("构造 Jev HTTP 客户端失败")?;
        Ok(Self {
            http,
            endpoint: connection.endpoint.clone(),
            api_key: connection.api_key.clone(),
            model: connection.model.clone(),
        })
    }
}

impl JevEvaluator for HttpJevClient {
    fn evaluate<'a>(
        &'a self,
        state: &'a Value,
        questions: Map<String, Value>,
        timeout: Duration,
    ) -> JevFuture<'a, Result<SystemOneReply>> {
        Box::pin(async move {
            // 1. 组装 System One 评估报文并附带超时保护发起 POST 请求
            let body = serde_json::json!({
                "state": state,
                "model": self.model,
                "questions": Value::Object(questions),
            });
            let response = self
                .http
                .post(&self.endpoint)
                .timeout(timeout.max(Duration::from_secs(1)))
                .bearer_auth(&self.api_key)
                .header("User-Agent", concat!("sai/", env!("CARGO_PKG_VERSION")))
                .json(&body)
                .send()
                .await
                .context("Jev System One 请求发送失败")?;

            // 2. 校验状态码并解析 JSON 答案
            let status = response.status();
            let text = response
                .text()
                .await
                .context("读取 Jev System One 响应失败")?;
            if !status.is_success() {
                bail!("Jev 返回 HTTP {status}: {}", clip_chars(&text, 300));
            }
            serde_json::from_str::<SystemOneReply>(&text)
                .with_context(|| format!("解析 Jev 响应 JSON 失败: {}", clip_chars(&text, 300)))
        })
    }
}

/// 借助任意 `JevEvaluator` 一次请求批量评估多个 Noul 是/否问题。
///
/// 参数:
/// - `evaluator`: Jev 评估器实现
/// - `state`: 共享上下文依据
/// - `questions`: 问题 ID 到 `NoulQuestion` 的映射
/// - `timeout`: 超时时长
///
/// 返回:
/// - 问题 ID 到 `[0.0, 1.0]` 概率值的映射
pub async fn evaluate_nouls(
    evaluator: &dyn JevEvaluator,
    state: &Value,
    questions: &BTreeMap<String, NoulQuestion>,
    timeout: Duration,
) -> Result<BTreeMap<String, f64>> {
    if questions.is_empty() {
        return Ok(BTreeMap::new());
    }
    let reply = evaluator
        .evaluate(state, encode_nouls(questions), timeout)
        .await?;
    Ok(noul_probabilities(&reply.answers))
}

/// 将 Noul 问题表编码为 System One 协议对象。
pub fn encode_nouls(questions: &BTreeMap<String, NoulQuestion>) -> Map<String, Value> {
    questions
        .iter()
        .map(|(id, q)| {
            (
                id.clone(),
                serde_json::json!({
                    "type": "noul",
                    "instructions": q.instructions,
                    "criteria": {
                        "true": q.criteria_true,
                        "false": q.criteria_false,
                    },
                }),
            )
        })
        .collect()
}

/// 从原始 `answers` 中提取并截断至 `[0.0, 1.0]` 的全部 Noul 概率值。
pub fn noul_probabilities(answers: &Map<String, Value>) -> BTreeMap<String, f64> {
    answers
        .iter()
        .filter_map(|(id, answer)| {
            answer
                .get("noul")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .map(|v| (id.clone(), v.clamp(0.0, 1.0)))
        })
        .collect()
}

/// 严格校验并解析单个 Choice 答案：
/// 选中项必须合法、分布必须覆盖且仅覆盖全部允许标签、选中项为概率最大项且概率之和为 1。
///
/// 参数:
/// - `answer`: 原始单题 JSON 答案
/// - `labels`: 允许的候选标签集合
///
/// 返回:
/// - 校验通过返回 `Ok(ChoiceVerdict)`，任意字段缺失或分布不一致时返回错误
pub fn parse_choice(answer: &Value, labels: &[&str]) -> Result<ChoiceVerdict> {
    // 1. 校验答案类型、选中项合法性与整体置信度范围
    if answer.get("type").and_then(Value::as_str) != Some("choice") {
        bail!("答案类型不是 choice");
    }
    let choice = answer
        .get("choice")
        .and_then(Value::as_str)
        .filter(|c| labels.contains(c))
        .ok_or_else(|| anyhow::anyhow!("choice 缺失或不在允许标签集中"))?;
    let confidence = answer
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|v| is_valid_probability(*v))
        .ok_or_else(|| anyhow::anyhow!("confidence 缺失或越界"))?;

    // 2. 校验 probabilities 严格覆盖全部标签且无多余字段
    let probs = answer
        .get("probabilities")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("probabilities 缺失"))?;
    if probs.len() != labels.len() {
        bail!("probabilities 标签数量与允许列表不一致");
    }
    let mut sum = 0.0;
    for label in labels {
        let p = probs
            .get(*label)
            .and_then(Value::as_f64)
            .filter(|v| is_valid_probability(*v))
            .ok_or_else(|| anyhow::anyhow!("标签 {label} 概率缺失或越界"))?;
        sum += p;
    }

    // 3. 校验选中项为最大概率项且概率之和接近 1.0
    let chosen_prob = probs[choice].as_f64().unwrap_or_default();
    if probs
        .values()
        .filter_map(Value::as_f64)
        .any(|p| p > chosen_prob)
    {
        bail!("选中标签并非概率分布中的最大项");
    }
    if (sum - 1.0).abs() > SUM_TOLERANCE {
        bail!("probabilities 总和偏离 1.0");
    }
    Ok(ChoiceVerdict {
        choice: choice.to_string(),
        probability: chosen_prob,
        confidence,
    })
}

fn is_valid_probability(v: f64) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_nouls_and_parses_clamped_probabilities() {
        let mut qs = BTreeMap::new();
        qs.insert(
            "c0".into(),
            NoulQuestion {
                instructions: Value::String("Need tool?".into()),
                criteria_true: "yes".into(),
                criteria_false: "no".into(),
            },
        );
        let encoded = encode_nouls(&qs);
        assert_eq!(encoded["c0"]["type"], "noul");
        assert_eq!(encoded["c0"]["criteria"]["true"], "yes");

        let reply: SystemOneReply = serde_json::from_value(json!({
            "model": "jev-1.13",
            "answers": {
                "c0": { "type": "noul", "noul": 0.78 },
                "c1": { "type": "noul", "noul": 1.6 },
                "other": { "type": "choice", "choice": "allow" }
            }
        }))
        .unwrap();
        let probs = noul_probabilities(&reply.answers);
        assert_eq!(probs.get("c0"), Some(&0.78));
        assert_eq!(probs.get("c1"), Some(&1.0));
        assert!(!probs.contains_key("other"));
    }

    #[test]
    fn choice_validation_enforces_complete_consistent_distribution() {
        let labels = ["allow", "deny", "abstain"];
        let valid = json!({
            "type": "choice",
            "choice": "allow",
            "confidence": 0.91,
            "probabilities": { "allow": 0.94, "deny": 0.03, "abstain": 0.03 }
        });
        let parsed = parse_choice(&valid, &labels).unwrap();
        assert_eq!(parsed.choice, "allow");
        assert_eq!(parsed.probability, 0.94);

        let invalid_cases = [
            json!({"type": "noul", "noul": 0.9}),
            json!({"type": "choice", "choice": "allow", "confidence": 0.9, "probabilities": {"allow": 0.4, "deny": 0.5, "abstain": 0.1}}),
            json!({"type": "choice", "choice": "allow", "confidence": 0.9, "probabilities": {"allow": 0.6, "deny": 0.6, "abstain": 0.1}}),
            json!({"type": "choice", "choice": "allow", "confidence": 0.9, "probabilities": {"allow": 0.9, "deny": 0.1}}),
        ];
        for bad in invalid_cases {
            assert!(
                parse_choice(&bad, &labels).is_err(),
                "应拒绝非法分布: {bad}"
            );
        }
    }
}
