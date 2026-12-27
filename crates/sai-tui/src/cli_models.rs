//! 【命令行】【模型查询】通过本地目录展示模型与等级，不创建会话或连接供应商。

use std::io::{self, Write};

use anyhow::{Result, ensure};
use serde::Serialize;
use unicode_width::UnicodeWidthStr;

use crate::cli_args::{Cli, ModelQuery};
use crate::kernel::{BuiltinLaunchConfig, ai::ModelSpec, config::ModelRegistry};
use crate::sanitize::sanitize_inline;

/// 只输出目录公开字段，避免序列化包含密钥、请求头等配置的模型规格。
#[derive(Serialize)]
struct ModelRow<'a> {
    id: &'a str,
    provider: &'a str,
    full_id: String,
    name: &'a str,
    configured: bool,
    default: bool,
    thinking_levels: Vec<&'static str>,
}

impl<'a> ModelRow<'a> {
    /// 【命令行】【模型摘要】根据 model 和默认模型完整键 default_key 生成可公开展示的记录。
    fn new(model: &'a ModelSpec, default_key: &str) -> Self {
        let full_id = model.full_key();
        Self {
            id: &model.id,
            provider: &model.provider,
            default: full_id == default_key,
            full_id,
            name: &model.name,
            configured: model.is_configured(),
            thinking_levels: model
                .effective_thinking_levels()
                .iter()
                .map(|v| v.as_str())
                .collect(),
        }
    }
}

/// 【命令行】【查询选项】将 cli 顶层查询选项转交与子命令共用的入口，返回查询结果。
pub fn run_flags(cli: &mut Cli) -> Result<()> {
    let thinking = cli.list_thinking.is_some();
    let query = ModelQuery {
        id: cli.list_thinking.take().flatten(),
        target: std::mem::take(&mut cli.target),
        configured: cli.configured,
        json: cli.json,
    };
    run(query, thinking)
}

/// 【命令行】【读取目录】按 query 过滤模型，thinking 为真时只展示目标模型的等级，返回输出结果。
pub fn run(query: ModelQuery, thinking: bool) -> Result<()> {
    // 1. 【命令行】【匹配模型】启动和查询共用一套 ID 与等级解析规则
    let registry = ModelRegistry::load_checked(&BuiltinLaunchConfig::default())?;
    let provider = query.target.provider.as_deref();
    ensure!(
        query.id.is_none() || query.target.model.is_none(),
        "请只指定一个模型 ID"
    );
    let id = query.id.as_deref().or(query.target.model.as_deref());
    let default_key = registry.default_model().full_key();
    let mut output = io::stdout().lock();
    if thinking || id.is_some() {
        let (model, _) = registry.select_model(provider, id, None, None)?;
        let row = ModelRow::new(&model, &default_key);
        ensure!(
            !query.configured || row.configured,
            "模型 {} 尚未配置",
            row.full_id
        );
        if thinking {
            return if query.json {
                writeln!(output, "{}", serde_json::to_string(&row)?).map_err(Into::into)
            } else {
                writeln!(
                    output,
                    "{}  {}",
                    sanitize_inline(&row.full_id),
                    row.thinking_levels.join(" ")
                )
                .map_err(Into::into)
            };
        }
        return print_models(&mut output, &[row], query.json);
    }
    // 2. 【命令行】【过滤目录】先验证供应商名称，空的已配置列表仍允许脚本得到空数组
    let mut models = registry.sorted_models();
    if let Some(provider) = provider {
        models.retain(|m| m.provider.eq_ignore_ascii_case(provider));
        ensure!(
            !models.is_empty(),
            "未知供应商 `{provider}`，请用 `sai models` 查看目录"
        );
    }
    let rows: Vec<_> = models
        .into_iter()
        .filter(|m| !query.configured || m.is_configured())
        .map(|m| ModelRow::new(m, &default_key))
        .collect();
    print_models(&mut output, &rows, query.json)
}

/// 【命令行】【打印目录】以 JSON 或按终端列宽对齐的文本向 out 写入 rows，返回写入结果。
fn print_models(out: &mut impl Write, rows: &[ModelRow<'_>], json: bool) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string(rows)?)?;
    } else if rows.is_empty() {
        writeln!(
            out,
            "没有已配置的模型。进入 sai 后可用 /connect 接入供应商。"
        )?;
    } else {
        let width = rows
            .iter()
            .map(|r| r.full_id.width())
            .max()
            .unwrap_or_default()
            .clamp(14, 48);
        writeln!(
            out,
            "  供应商/模型 ID{:pad$}  配置    支持的思考等级    (* 默认)",
            "",
            pad = width - 14
        )?;
        for row in rows {
            let id = sanitize_inline(&row.full_id);
            let mark = if row.default { '*' } else { ' ' };
            let status = if row.configured {
                "已配置"
            } else {
                "未配置"
            };
            let pad = width.saturating_sub(id.width());
            writeln!(
                out,
                "{mark} {id}{:pad$}  {status}  {}",
                "",
                row.thinking_levels.join(" ")
            )?;
        }
    }
    Ok(())
}
