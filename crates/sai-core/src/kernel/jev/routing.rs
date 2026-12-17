//! 【内置内核】【Jev 路由候选评估与阈值筛选】负责将延迟工具、未加载 Skill 与跨会话记忆
//! 抽象为统一候选集，生成批量 Noul 问题并按概率阈值与分类配额筛选出最相关资源。

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::client::NoulQuestion;

/// 提交给 Jev 评估时单条候选简介的最大字符数。
const MAX_DESCRIPTION_CHARS: usize = 400;

/// 参与 Jev 路由暴露决策的候选资源类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// 延迟暴露的内置或扩展工具
    Tool,
    /// 已发现但尚未注入/读取的 `SKILL.md` 技能
    Skill,
    /// 跨会话持久化记忆条目
    Memory,
}

impl CandidateKind {
    /// 返回提交给 Jev 的资源类别标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Skill => "skill",
            Self::Memory => "memory",
        }
    }
}

/// 等待 Jev 判断是否应当暴露给模型的单个候选资源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub name: String,
    pub description: String,
}

impl Candidate {
    /// 构造候选条目并规范化折叠空白与截断超长简介。
    ///
    /// 参数:
    /// - `kind`: 资源类别
    /// - `name`: 唯一资源名称
    /// - `description`: 原始描述文本
    ///
    /// 返回:
    /// - 规整后的 `Candidate`
    pub fn new(kind: CandidateKind, name: impl Into<String>, description: &str) -> Self {
        let compact = description.split_whitespace().collect::<Vec<_>>().join(" ");
        let clipped = if compact.chars().count() > MAX_DESCRIPTION_CHARS {
            let head: String = compact.chars().take(MAX_DESCRIPTION_CHARS).collect();
            format!("{head}…")
        } else {
            compact
        };
        Self {
            kind,
            name: name.into(),
            description: clipped,
        }
    }
}

/// Jev 路由筛选后的命中集合（按概率降序排列）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub tools: Vec<String>,
    pub skills: Vec<String>,
    pub memories: Vec<String>,
}

impl Selection {
    /// 判断是否未命中任何工具、技能或记忆。
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.skills.is_empty() && self.memories.is_empty()
    }
}

/// 路由筛选阈值与各类型条数上限。
#[derive(Debug, Clone, Copy)]
pub struct SelectionLimits {
    pub threshold: f64,
    pub max_tools: usize,
    pub max_skills: usize,
    pub max_memories: usize,
}

/// 从全量候选中剔除已暴露项，保持原顺序返回待评估候选。
pub fn pending_candidates(
    all: Vec<Candidate>,
    is_exposed: impl Fn(&Candidate) -> bool,
) -> Vec<Candidate> {
    all.into_iter().filter(|c| !is_exposed(c)).collect()
}

/// 构造全部路由问题共享的 System One `state` 对象。
///
/// 参数:
/// - `need`: 用户当前请求或模型在 `request_capability` 中描述的能力需求
/// - `recent_conversation`: 截断后的近期对话背景摘要
/// - `already_available`: 当前已可直接使用的工具/技能名列表
///
/// 返回:
/// - 共享判断上下文 JSON
pub fn build_routing_state(
    need: &str,
    recent_conversation: &str,
    already_available: &[String],
) -> Value {
    json!({
        "request": need,
        "recent_conversation": recent_conversation,
        "already_available": already_available,
    })
}

/// 为每个候选生成一条带确定性问题 ID（`c0`、`c1`...）的 Noul 问题。
pub fn build_routing_questions(candidates: &[Candidate]) -> BTreeMap<String, NoulQuestion> {
    candidates
        .iter()
        .enumerate()
        .map(|(idx, cand)| (question_id(idx), question_for_candidate(cand)))
        .collect()
}

/// 单条带概率分数的 Jev 路由评估条目（供 TUI 展板呈现决策依据）。
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredCandidate {
    pub kind: CandidateKind,
    pub name: String,
    pub probability: f64,
}

/// 包含概率明细与近阈值未命中候选的完整路由筛选结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DetailedSelection {
    pub selection: Selection,
    pub selected: Vec<ScoredCandidate>,
    pub near_misses: Vec<ScoredCandidate>,
}

/// 按概率阈值过滤并按各类上限截取最终命中结果。
///
/// 参数:
/// - `candidates`: 与问题顺序一致的候选切片
/// - `answers`: 问题 ID 到概率值的映射
/// - `limits`: 最低概率与各类型数量上限
///
/// 返回:
/// - 概率降序排列的 `Selection`
#[cfg(test)]
pub fn select_candidates(
    candidates: &[Candidate],
    answers: &BTreeMap<String, f64>,
    limits: SelectionLimits,
) -> Selection {
    select_candidates_detailed(candidates, answers, limits).selection
}

/// 按概率阈值与配额筛选候选，同时保留每项命中概率与最高分未命中参考项（供 TUI 展示与调参）。
///
/// 参数:
/// - `candidates`: 与问题顺序一致的候选切片
/// - `answers`: 问题 ID 到概率值的映射
/// - `limits`: 最低概率与各类型数量上限
///
/// 返回:
/// - 带概率明细的 `DetailedSelection`
pub fn select_candidates_detailed(
    candidates: &[Candidate],
    answers: &BTreeMap<String, f64>,
    limits: SelectionLimits,
) -> DetailedSelection {
    // 1. 收集全部已返回分数的候选并按概率降序排列
    let mut all_scored: Vec<(f64, &Candidate)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, cand)| {
            let prob = *answers.get(&question_id(idx))?;
            Some((prob, cand))
        })
        .collect();
    all_scored.sort_by(|a, b| b.0.total_cmp(&a.0));

    // 2. 达标候选按资源类别配额入选，未达标或超配额的高分候选保留前 3 条作为调参参考
    let mut out = DetailedSelection::default();
    for (prob, cand) in all_scored {
        if prob >= limits.threshold {
            let accepted = match cand.kind {
                CandidateKind::Tool if out.selection.tools.len() < limits.max_tools => {
                    out.selection.tools.push(cand.name.clone());
                    true
                }
                CandidateKind::Skill if out.selection.skills.len() < limits.max_skills => {
                    out.selection.skills.push(cand.name.clone());
                    true
                }
                CandidateKind::Memory if out.selection.memories.len() < limits.max_memories => {
                    out.selection.memories.push(cand.name.clone());
                    true
                }
                _ => false,
            };
            if accepted {
                out.selected.push(ScoredCandidate {
                    kind: cand.kind,
                    name: cand.name.clone(),
                    probability: prob,
                });
                continue;
            }
        }
        if out.near_misses.len() < 3 {
            out.near_misses.push(ScoredCandidate {
                kind: cand.kind,
                name: cand.name.clone(),
                probability: prob,
            });
        }
    }
    out
}

/// 返回候选下标对应的稳定问题 ID。
pub fn question_id(index: usize) -> String {
    format!("c{index}")
}

fn question_for_candidate(candidate: &Candidate) -> NoulQuestion {
    if candidate.kind == CandidateKind::Memory {
        return NoulQuestion {
            instructions: json!({
                "capability": {
                    "kind": "memory",
                    "name": candidate.name,
                    "description": candidate.description,
                },
                "question": "Does this cross-session memory note contain context or preferences relevant to `request`, given `recent_conversation` as background?",
            }),
            criteria_true: "The memory note directly helps answer or execute the current request, or states user/project constraints that apply here.".into(),
            criteria_false: "The memory note is unrelated to the current task or redundant with recent_conversation.".into(),
        };
    }
    NoulQuestion {
        instructions: json!({
            "capability": {
                "kind": candidate.kind.as_str(),
                "name": candidate.name,
                "description": candidate.description,
            },
            "question": "An AI coding assistant is handling `request`, with `recent_conversation` as background. It can already use every item in `already_available`. Will the assistant need `capability` to carry out `request`?",
        }),
        criteria_true: "The capability is directly useful for this request: the task clearly calls for what it does, or the request explicitly names it.".into(),
        criteria_false: "The capability is unrelated, only loosely related, or the request can be handled by conversation alone or by already_available items.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_candidates_by_threshold_and_per_kind_caps() {
        let cands = vec![
            Candidate::new(CandidateKind::Tool, "memory_search", "Search memories."),
            Candidate::new(CandidateKind::Tool, "clock_now", "Current time."),
            Candidate::new(
                CandidateKind::Skill,
                "drawio",
                "Draw architecture diagrams.",
            ),
            Candidate::new(
                CandidateKind::Memory,
                "deploy-rules",
                "Production deployment conventions.",
            ),
        ];
        let answers = BTreeMap::from([
            ("c0".into(), 0.72),
            ("c1".into(), 0.91),
            ("c2".into(), 0.40),
            ("c3".into(), 0.85),
        ]);
        let selected = select_candidates(
            &cands,
            &answers,
            SelectionLimits {
                threshold: 0.5,
                max_tools: 1,
                max_skills: 2,
                max_memories: 1,
            },
        );
        assert_eq!(selected.tools, vec!["clock_now"]);
        assert!(selected.skills.is_empty());
        assert_eq!(selected.memories, vec!["deploy-rules"]);
    }
}
