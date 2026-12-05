//! 【内置内核】【共享 BM25 文本分词与排序引擎】提供零外部依赖的中英文混合分词
//! （ASCII 词元小写 + CJK 相邻双字 bigram）与通用 BM25 相关性评分，供 `tool_search`、
//! `memory_search` 等模块共用。

use std::collections::{HashMap, HashSet};

/// 可参与 BM25 排序的单条文档快照。
#[derive(Debug, Clone)]
pub struct Bm25Doc {
    /// 原始可检索文本（用于精确子串加权）
    pub full_text: String,
    /// 预分词词元列表
    pub tokens: Vec<String>,
    /// 可选字段权重系数（默认 1.0）
    pub weight: f64,
}

impl Bm25Doc {
    /// 构造并预分词一条 BM25 文档。
    ///
    /// 参数:
    /// - `text`: 原始文本
    ///
    /// 返回:
    /// - 预分词完成的 `Bm25Doc`
    pub fn new(text: impl Into<String>) -> Self {
        let full_text = text.into();
        let tokens = tokenize_bm25(&full_text);
        Self {
            full_text,
            tokens,
            weight: 1.0,
        }
    }
}

/// 纯 Rust 中英文混合分词（ASCII 字母/数字/下划线/连字符/点号小写切词 + CJK 双字 bigram）。
///
/// 参数:
/// - `text`: 原始输入文本
///
/// 返回:
/// - 规范化后的词元列表
pub fn tokenize_bm25(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut ascii_buf = String::new();
    let mut prev_cjk: Option<char> = None;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            if let Some(c) = prev_cjk.take() {
                out.push(c.to_string());
            }
            ascii_buf.push(ch.to_ascii_lowercase());
        } else {
            flush_ascii_tokens(&mut ascii_buf, &mut out);
            if is_cjk(ch) {
                if let Some(prev) = prev_cjk {
                    let mut bi = String::with_capacity(6);
                    bi.push(prev);
                    bi.push(ch);
                    out.push(bi);
                } else {
                    out.push(ch.to_string());
                }
                prev_cjk = Some(ch);
            } else {
                prev_cjk = None;
            }
        }
    }
    flush_ascii_tokens(&mut ascii_buf, &mut out);
    out
}

/// 在文档集合上执行 BM25 评分（含精确子串加权），返回按得分降序排列的 `(文档下标, 得分)` 列表。
///
/// 参数:
/// - `docs`: 预分词文档切片
/// - `query`: 查询文本
/// - `limit`: 返回上限
///
/// 返回:
/// - 命中并排序后的 `(index, score)` 列表
pub fn score_bm25_docs(docs: &[Bm25Doc], query: &str, limit: usize) -> Vec<(usize, f64)> {
    if limit == 0 || docs.is_empty() {
        return Vec::new();
    }
    let q_tokens = tokenize_bm25(query);
    let q_lower = query.trim().to_ascii_lowercase();
    if q_tokens.is_empty() && q_lower.is_empty() {
        return Vec::new();
    }

    // 1. 计算平均文档长度与查询词项的文档频率（DF）
    let n = docs.len() as f64;
    let avg_dl = (docs.iter().map(|d| d.tokens.len()).sum::<usize>() as f64 / n).max(1.0);
    let unique_q: HashSet<&str> = q_tokens.iter().map(String::as_str).collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for doc in docs {
        let mut present = HashSet::new();
        for tok in &doc.tokens {
            if unique_q.contains(tok.as_str()) {
                present.insert(tok.as_str());
            }
        }
        for t in present {
            *df.entry(t).or_insert(0) += 1;
        }
    }

    // 2. 计算每条文档的 BM25 分数并叠加精确子串奖励
    const K1: f64 = 1.5;
    const B: f64 = 0.75;
    let mut scored = Vec::new();
    for (idx, doc) in docs.iter().enumerate() {
        let dl = doc.tokens.len().max(1) as f64;
        let mut tf_map: HashMap<&str, usize> = HashMap::new();
        for tok in &doc.tokens {
            if unique_q.contains(tok.as_str()) {
                *tf_map.entry(tok.as_str()).or_insert(0) += 1;
            }
        }
        let mut score = 0.0;
        for &qt in &unique_q {
            let tf = *tf_map.get(qt).unwrap_or(&0) as f64;
            if tf == 0.0 {
                continue;
            }
            let doc_freq = *df.get(qt).unwrap_or(&0) as f64;
            let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
            score += idf * ((tf * (K1 + 1.0)) / (tf + K1 * (1.0 - B + B * dl / avg_dl)));
        }
        if !q_lower.is_empty() && doc.full_text.to_ascii_lowercase().contains(&q_lower) {
            score += 4.0;
        }
        if score > 0.0 {
            scored.push((idx, score * doc.weight));
        }
    }

    // 3. 按得分降序、下标升序稳定截断返回
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit);
    scored
}

/// 拆分带下划线/点号/连字符的复合标识符，既保留完整标识符又补充子词元提升工具搜索召回率。
fn flush_ascii_tokens(buf: &mut String, out: &mut Vec<String>) {
    if buf.is_empty() {
        return;
    }
    let full = std::mem::take(buf);
    if full.len() >= 2 {
        out.push(full.clone());
    }
    if full.contains(['_', '-', '.']) {
        for part in full.split(['_', '-', '.']) {
            if part.len() >= 2 && part != full {
                out.push(part.to_string());
            }
        }
    }
}

fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_compound_tool_names_and_ranks_cjk_and_english_queries() {
        let docs = vec![
            Bm25Doc::new("memory_search: Search cross-session persistent memory notes 跨会话记忆检索"),
            Bm25Doc::new("clock_now: Return current local and UTC timestamp 查询当前时间"),
            Bm25Doc::new("skills_read: Read full SKILL.md instructions 读取技能文档"),
        ];
        let en = score_bm25_docs(&docs, "persistent memory", 3);
        assert_eq!(en.first().map(|x| x.0), Some(0));

        let zh = score_bm25_docs(&docs, "读取技能", 3);
        assert_eq!(zh.first().map(|x| x.0), Some(2));
    }
}
