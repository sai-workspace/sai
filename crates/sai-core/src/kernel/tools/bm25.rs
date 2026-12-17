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

/// 字段加权 BM25 文档（供工具检索按名称 > 关键词 > 命名空间 > 描述 > 参数名加权排序）。
#[derive(Debug, Clone)]
pub struct WeightedBm25Doc {
    /// 原始名称小写（用于精确/前缀/短名加权）
    pub name_lower: String,
    /// 所属命名空间小写（支持按 `namespace` 过滤）
    pub namespace_lower: String,
    /// 完整可检索文本小写（用于精确短语命中加权）
    pub full_text_lower: String,
    /// 拆分后的名称词元（用于前缀匹配加权）
    pub name_tokens: Vec<String>,
    /// 各字段预分词词元及对应权重 `(tokens, weight)`
    pub fields: Vec<(Vec<String>, f64)>,
}

impl WeightedBm25Doc {
    /// 【内置内核】【构造字段加权 BM25 工具文档】为名称、命名空间、关键词、描述与参数名分配差异化权重，
    /// 并补充英语简单复数词干提升召回率。
    ///
    /// 参数:
    /// - `name`: 工具名
    /// - `namespace`: 所属命名空间
    /// - `keywords`: 额外中英文关键词列表
    /// - `description`: 工具描述正文
    /// - `param_keys`: 空格分隔的参数键名文本
    ///
    /// 返回:
    /// - 预分词完成的 [`WeightedBm25Doc`]
    pub fn for_tool(
        name: &str,
        namespace: &str,
        keywords: &[&str],
        description: &str,
        param_keys: &str,
    ) -> Self {
        let name_tokens = tokenize_with_stems(name);
        let ns_tokens = tokenize_with_stems(namespace);
        let kw_text = keywords.join(" ");
        let kw_tokens = tokenize_with_stems(&kw_text);
        let desc_tokens = tokenize_with_stems(description);
        let param_tokens = tokenize_with_stems(param_keys);

        let full_text_lower =
            format!("{name} {namespace} {kw_text} {description} {param_keys}").to_ascii_lowercase();

        Self {
            name_lower: name.to_ascii_lowercase(),
            namespace_lower: namespace.to_ascii_lowercase(),
            full_text_lower,
            name_tokens: name_tokens.clone(),
            fields: vec![
                (name_tokens, 3.0),
                (kw_tokens, 2.2),
                (ns_tokens, 2.0),
                (desc_tokens, 1.0),
                (param_tokens, 0.4),
            ],
        }
    }
}

/// 【内置内核】【执行字段加权 BM25 工具排序】支持可选 `namespace` 过滤、词干展开、前缀命中奖励与短名偏好。
///
/// 参数:
/// - `docs`: 预分词字段加权文档切片
/// - `query`: 查询文本
/// - `namespace_filter`: 可选命名空间过滤前缀（不区分大小写）
/// - `limit`: 返回条数上限
///
/// 返回:
/// - 按综合相关性降序排列的 `(文档下标, 得分)` 列表
pub fn score_weighted_bm25_docs(
    docs: &[WeightedBm25Doc],
    query: &str,
    namespace_filter: Option<&str>,
    limit: usize,
) -> Vec<(usize, f64)> {
    if limit == 0 || docs.is_empty() {
        return Vec::new();
    }
    let ns_filter = namespace_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let q_tokens = tokenize_with_stems(query);
    let q_lower = query.trim().to_ascii_lowercase();
    if q_tokens.is_empty() && q_lower.is_empty() && ns_filter.is_none() {
        return Vec::new();
    }

    // 1. 先按可选命名空间筛出候选集；若仅传 namespace 无 query，则按字典序返回该命名空间下全部工具
    let candidate_indices: Vec<usize> = docs
        .iter()
        .enumerate()
        .filter_map(|(idx, doc)| {
            let ns_ok = match &ns_filter {
                Some(prefix) => {
                    doc.namespace_lower == *prefix || doc.namespace_lower.starts_with(prefix)
                }
                None => true,
            };
            ns_ok.then_some(idx)
        })
        .collect();
    if candidate_indices.is_empty() {
        return Vec::new();
    }
    if q_tokens.is_empty() && q_lower.is_empty() {
        return candidate_indices
            .into_iter()
            .take(limit)
            .map(|idx| (idx, 1.0))
            .collect();
    }

    // 2. 在候选集上统计各查询词的文档频率（DF）与加权平均文档长度
    let n = candidate_indices.len() as f64;
    let unique_q: HashSet<&str> = q_tokens.iter().map(String::as_str).collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    let mut total_weighted_len = 0.0f64;

    for &idx in &candidate_indices {
        let doc = &docs[idx];
        let mut present: HashSet<&str> = HashSet::new();
        for (tokens, weight) in &doc.fields {
            total_weighted_len += tokens.len() as f64 * (*weight);
            for tok in tokens {
                if unique_q.contains(tok.as_str()) {
                    present.insert(tok.as_str());
                }
            }
        }
        for t in present {
            *df.entry(t).or_insert(0) += 1;
        }
    }
    let avg_dl = (total_weighted_len / n).max(1.0);

    // 3. 计算 BM25F 加权得分，并叠加精确命中、名称前缀匹配与短名偏好奖励
    const K1: f64 = 1.5;
    const B: f64 = 0.65;
    let mut scored = Vec::new();
    for &idx in &candidate_indices {
        let doc = &docs[idx];
        let mut weighted_tf: HashMap<&str, f64> = HashMap::new();
        let mut dl = 0.0f64;
        for (tokens, weight) in &doc.fields {
            dl += tokens.len() as f64 * (*weight);
            for tok in tokens {
                if unique_q.contains(tok.as_str()) {
                    *weighted_tf.entry(tok.as_str()).or_insert(0.0) += *weight;
                }
            }
        }
        dl = dl.max(1.0);

        let mut score = 0.0;
        for &qt in &unique_q {
            let tf = *weighted_tf.get(qt).unwrap_or(&0.0);
            if tf <= 0.0 {
                continue;
            }
            let doc_freq = *df.get(qt).unwrap_or(&0) as f64;
            let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
            score += idf * ((tf * (K1 + 1.0)) / (tf + K1 * (1.0 - B + B * dl / avg_dl)));
        }

        // 3.1 名称前缀匹配奖励（输入部分前缀如 `mem` 或 `hist` 时可稳定召回）
        let mut prefix_bonus = 0.0;
        for &qt in &unique_q {
            if qt.len() >= 3
                && doc
                    .name_tokens
                    .iter()
                    .any(|nt| nt.starts_with(qt) && nt.as_str() != qt)
            {
                prefix_bonus += 1.6;
            }
        }
        score += prefix_bonus;

        // 3.2 精确名称/短语命中与短名偏好微调
        if !q_lower.is_empty() {
            if doc.name_lower == q_lower {
                score += 10.0;
            } else if doc.name_lower.contains(&q_lower) {
                score += 5.0;
            } else if doc.full_text_lower.contains(&q_lower) {
                score += 2.5;
            }
        }
        if score > 0.0 {
            let brevity = 1.0 + 0.15 / (1.0 + (doc.name_lower.len() as f64 / 16.0));
            scored.push((idx, score * brevity));
        }
    }

    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit);
    scored
}

/// 在基础中英文分词基础上附加英语简单复数词干（如 `memories -> memory`、`files -> file`）。
fn tokenize_with_stems(text: &str) -> Vec<String> {
    let base = tokenize_bm25(text);
    let mut out = Vec::with_capacity(base.len() + base.len() / 4);
    for tok in base {
        if let Some(stem) = stem_english_plural(&tok) {
            out.push(stem);
        }
        out.push(tok);
    }
    out
}

/// 轻量英语复数归一化（仅处理纯小写 ASCII 词元，避免破坏标识符原貌）。
fn stem_english_plural(token: &str) -> Option<String> {
    if token.len() < 4 || !token.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if let Some(prefix) = token.strip_suffix("ies")
        && prefix.len() >= 2
    {
        return Some(format!("{prefix}y"));
    }
    if (token.ends_with("ches")
        || token.ends_with("shes")
        || token.ends_with("xes")
        || token.ends_with("zes")
        || token.ends_with("ses"))
        && token.len() >= 5
    {
        return Some(token[..token.len() - 2].to_string());
    }
    if token.ends_with('s')
        && !token.ends_with("ss")
        && !token.ends_with("us")
        && !token.ends_with("is")
    {
        return Some(token[..token.len() - 1].to_string());
    }
    None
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
            Bm25Doc::new(
                "memory_search: Search cross-session persistent memory notes 跨会话记忆检索",
            ),
            Bm25Doc::new("clock_now: Return current local and UTC timestamp 查询当前时间"),
            Bm25Doc::new("skills_read: Read full SKILL.md instructions 读取技能文档"),
        ];
        let en = score_bm25_docs(&docs, "persistent memory", 3);
        assert_eq!(en.first().map(|x| x.0), Some(0));

        let zh = score_bm25_docs(&docs, "读取技能", 3);
        assert_eq!(zh.first().map(|x| x.0), Some(2));
    }

    #[test]
    fn weighted_bm25_ranks_name_above_description_supports_plurals_and_namespace_filter() {
        let docs = vec![
            WeightedBm25Doc::for_tool(
                "memory_search",
                "memory",
                &["notes", "记忆"],
                "Search cross-session notes",
                "query limit",
            ),
            WeightedBm25Doc::for_tool(
                "history_search",
                "history",
                &["recall", "历史"],
                "Search past compacted memory and conversation turns",
                "queries limit",
            ),
        ];

        // 名称命中权重(3.0)高于描述命中(1.0)，且复数 `memories` 应归一化命中 `memory_search`
        let hits = score_weighted_bm25_docs(&docs, "memories", None, 2);
        assert_eq!(hits.first().map(|x| x.0), Some(0));

        // 命名空间过滤仅返回目标分组
        let filtered = score_weighted_bm25_docs(&docs, "search", Some("history"), 4);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, 1);
    }
}
