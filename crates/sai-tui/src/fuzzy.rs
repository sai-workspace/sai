//! 【终端搜索】【模糊匹配】空格分隔的词可以分别命中不同字段，单个词不能跨字段拼接。

use std::cell::RefCell;
use std::cmp::Reverse;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

thread_local! {
    // 【终端搜索】【复用内存】匹配器的工作区约 135 KiB，避免每次重绘列表重新分配
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

/// 【终端搜索】【排序】对已限定范围的 items 按 query 匹配 fields，返回相关性降序的原始条目，分数相同保持原序。
pub(crate) fn ranked<'a, T, const N: usize>(
    query: &str,
    items: impl IntoIterator<Item = T>,
    fields: impl Fn(&T) -> [&'a str; N],
) -> Vec<T> {
    if query.trim().is_empty() {
        return items.into_iter().collect();
    }
    let mut search = Query::new(query);
    let mut hits: Vec<_> = items
        .into_iter()
        .filter_map(|item| {
            let score = search.score(&fields(&item))?;
            Some((Reverse(score), item))
        })
        .collect();
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, item)| item).collect()
}

/// 完整字段优先，其次比较连续性、单词边界与间距，同分时优先第一列。
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    exact: usize,
    score: usize,
    primary: usize,
}

pub(crate) struct Query {
    pattern: Pattern,
    buffer: Vec<char>,
    negative: Vec<bool>,
    best: Vec<Option<Rank>>,
    literal: Option<String>,
}

impl Query {
    /// 【终端搜索】【解析查询】解析输入 text，保留原有忽略大小写行为，支持前缀、后缀、连续匹配和排除词。
    pub fn new(text: &str) -> Self {
        let text = text.trim();
        let mut pattern = Pattern::parse(text, CaseMatching::Ignore, Normalization::Smart);
        // 【终端搜索】【排除词】统一获取正向分数后再判断排除，确保每个字段都参与否决
        let negative = pattern
            .atoms
            .iter_mut()
            .map(|a| std::mem::take(&mut a.negative))
            .collect();
        // 【终端搜索】【长粘贴】匹配库对单词使用 u16 计分，过长的整段粘贴回退到字面查找
        let literal = pattern
            .atoms
            .iter()
            .any(|a| a.needle_text().len() > 2048)
            .then(|| text.to_lowercase());
        Self {
            best: vec![None; pattern.atoms.len()],
            pattern,
            negative,
            buffer: Vec::new(),
            literal,
        }
    }

    /// 【终端搜索】【保序筛选】检查 fields 是否命中全部正向词且不包含排除词，返回匹配结果。
    pub fn matches(&mut self, fields: &[&str]) -> bool {
        self.score(fields).is_some()
    }

    /// 【终端搜索】【跨字段计分】取每个词在 fields 中的最高分，任意字段触发排除词即返回空。
    fn score(&mut self, fields: &[&str]) -> Option<Rank> {
        if let Some(literal) = &self.literal {
            return fields
                .iter()
                .any(|s| s.to_lowercase().contains(literal))
                .then_some(Rank::default());
        }
        self.best.fill(None);
        MATCHER.with_borrow_mut(|matcher| {
            // 1. 【终端搜索】【字段匹配】每个字段只转换一次，多个词共用字符缓冲区
            for (column, &field) in fields.iter().enumerate() {
                if field.is_empty() {
                    continue;
                }
                let value = Utf32Str::new(field, &mut self.buffer);
                for (i, atom) in self.pattern.atoms.iter().enumerate() {
                    // 【终端搜索】【连续匹配】补查最后一个起点，兼容 0.3.1 的 Unicode 子串右边界
                    let score = atom.score(value, matcher).or_else(|| {
                        if atom.kind == AtomKind::Substring {
                            matcher.postfix_match(value, atom.needle_text())
                        } else {
                            None
                        }
                    });
                    if let Some(score) = score {
                        if self.negative[i] {
                            return None;
                        }
                        let best = &mut self.best[i];
                        let rank = Rank {
                            exact: usize::from(value.len() == atom.needle_text().len()),
                            score: usize::from(score),
                            primary: usize::from(column == 0),
                        };
                        *best = (*best).max(Some(rank));
                    }
                }
            }
            // 2. 【终端搜索】【合并结果】只含排除词时分数相同，不改变原有顺序
            let mut total = Rank::default();
            for (&negative, best) in self.negative.iter().zip(&self.best) {
                if !negative {
                    let rank = (*best)?;
                    total.exact += rank.exact;
                    total.score += rank.score;
                    total.primary += rank.primary;
                }
            }
            Some(total)
        })
    }

    /// 【终端搜索】【命令排序】匹配命令名 name，只有未命中名称时才按说明 description 排在后面。
    pub fn command_rank(
        &mut self,
        name: &str,
        description: &str,
    ) -> Option<impl Ord + Copy + use<>> {
        let rank = self.score(&[name, description])?;
        Some((rank.primary, rank))
    }

    /// 【终端搜索】【高亮位置】返回可见字段 text 中各正向词命中的字素下标，升序且不重复。
    pub fn indices(&mut self, text: &str) -> Vec<u32> {
        let mut indices = Vec::new();
        if self.pattern.atoms.is_empty() || self.literal.is_some() || text.is_empty() {
            return indices;
        }
        let value = Utf32Str::new(text, &mut self.buffer);
        MATCHER.with_borrow_mut(|matcher| {
            for (atom, &negative) in self.pattern.atoms.iter().zip(&self.negative) {
                if !negative {
                    let before = indices.len();
                    if atom.indices(value, matcher, &mut indices).is_none() {
                        indices.truncate(before);
                        if atom.kind == AtomKind::Substring {
                            matcher.postfix_indices(value, atom.needle_text(), &mut indices);
                        }
                    }
                }
            }
        });
        indices.sort_unstable();
        indices.dedup();
        indices
    }
}
