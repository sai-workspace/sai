//! 【内置内核】【Code Mode Heredoc 输入块解析器】支持在 `exec` 脚本中通过
//! `// @input: <name> <<'END'` 声明零转义多行原始文本块，并注入为只读全局 `inputs.<name>`，
//! 同时以等量空行替换被剥离块以确保 QuickJS 语法与运行时报错行号与源码严格对齐。

use std::collections::BTreeMap;

/// Heredoc 输入块指令前缀。
pub const INPUT_BLOCK_PREFIX: &str = "// @input:";

/// 单脚本允许声明的最大输入块数量。
const MAX_INPUT_BLOCKS: usize = 64;

/// 保留原型属性名，禁止作为 `inputs.<name>` 键名防止原型冲突。
const RESERVED_INPUT_NAMES: &[&str] = &[
    "__proto__",
    "prototype",
    "constructor",
    "toString",
    "valueOf",
];

/// 输入块预解析结果（含行号保真的 JS 代码与只读输入映射）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInputBlocks {
    /// 剥离所有 `// @input:` 块并以空行占位后的纯 JS 源码
    pub code: String,
    /// 提取出的 `inputs.<name> -> 原始正文` 映射
    pub inputs: BTreeMap<String, String>,
}

/// 【内置内核】【提取并校验 `// @input:` 输入块】按行扫描源码，提取所有 Heredoc 输入块并保持原行号不变。
///
/// 语法格式：
/// ```js
/// // @input: readme <<'END'
/// 任意原始文本（无需任何引号、反引号或反斜杠转义）
/// END
/// ```
/// 支持 `<<'TAG'`、`<<"TAG"` 与 `<<TAG` 三种定界符写法；关闭行必须独占一行且仅包含 `<TAG>`。
///
/// 参数:
/// - `source`: 待解析的 `exec` 脚本源码（已剥离可选首行 `// @exec:` pragma）
///
/// 返回:
/// - `Ok(ParsedInputBlocks)`: 剥离后的 JS 源码与只读 `inputs` 字典
/// - `Err(String)`: 语法非法、重名或未闭合时的可读诊断错误
pub fn extract_input_blocks(source: &str) -> Result<ParsedInputBlocks, String> {
    let normalized = source.replace("\r\n", "\n");
    if !normalized.contains(INPUT_BLOCK_PREFIX) {
        return Ok(ParsedInputBlocks {
            code: normalized,
            inputs: BTreeMap::new(),
        });
    }

    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut output_lines: Vec<&str> = Vec::with_capacity(lines.len());
    let mut inputs: BTreeMap<String, String> = BTreeMap::new();
    let mut idx = 0usize;

    // 1. 顺序扫描每一行，识别顶层 `// @input:` 指令并收集正文直至匹配的关闭标签
    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix(INPUT_BLOCK_PREFIX) else {
            output_lines.push(line);
            idx += 1;
            continue;
        };

        let start_line_no = idx + 1;
        let (name, tag) = parse_input_header(rest, start_line_no)?;
        if inputs.len() >= MAX_INPUT_BLOCKS {
            return Err(format!(
                "第 {start_line_no} 行 `// @input:` 超出单脚本最多 {MAX_INPUT_BLOCKS} 个输入块限制"
            ));
        }
        if inputs.contains_key(&name) {
            return Err(format!(
                "第 {start_line_no} 行 `// @input:` 重复声明了同名输入块 `{name}`"
            ));
        }

        // 2. 用空行替换指令行，并向后搜寻独占一行的闭合标签
        output_lines.push("");
        idx += 1;
        let mut body_lines: Vec<&str> = Vec::new();
        let mut closed = false;
        while idx < lines.len() {
            let candidate = lines[idx];
            if candidate == tag {
                output_lines.push("");
                idx += 1;
                closed = true;
                break;
            }
            body_lines.push(candidate);
            output_lines.push("");
            idx += 1;
        }
        if !closed {
            return Err(format!(
                "第 {start_line_no} 行 `// @input: {name}` 缺少独立的闭合标签行 `{tag}`（闭合标签不能带注释或前后空白）"
            ));
        }
        inputs.insert(name, body_lines.join("\n"));
    }

    Ok(ParsedInputBlocks {
        code: output_lines.join("\n"),
        inputs,
    })
}

/// 判断单行文本是否为 `// @input:` 指令或内部正文起点，供前端标题摘要跳过输入块头。
///
/// 参数:
/// - `line`: 原始代码行
///
/// 返回:
/// - 若为 `// @input:` 指令行返回 `true`
pub fn is_input_directive_line(line: &str) -> bool {
    line.trim_start().starts_with(INPUT_BLOCK_PREFIX)
}

/// 解析 `// @input:` 后的 `<name> <<'TAG'` 头部声明。
fn parse_input_header(rest: &str, line_no: usize) -> Result<(String, String), String> {
    let trimmed = rest.trim();
    let Some((name_raw, delim_raw)) = trimmed.split_once("<<") else {
        return Err(format!(
            "第 {line_no} 行 `// @input:` 语法无效，应为 `// @input: <name> <<'END'`"
        ));
    };

    let name = name_raw.trim();
    if !is_valid_input_name(name) {
        return Err(format!(
            "第 {line_no} 行 `// @input:` 输入名 `{name}` 非法，必须是合法 JS 标识符且不得为保留属性名"
        ));
    }

    let tag = parse_heredoc_tag(delim_raw.trim(), line_no)?;
    Ok((name.to_string(), tag))
}

/// 解析 `<<` 之后的定界标签（支持 `'TAG'`、`"TAG"` 与裸 `TAG`）。
fn parse_heredoc_tag(raw: &str, line_no: usize) -> Result<String, String> {
    if raw.is_empty() {
        return Err(format!(
            "第 {line_no} 行 `// @input:` 缺少 Heredoc 定界标签，例如 `<<'END'`"
        ));
    }
    let unwrapped = if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        inner
    } else if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        inner
    } else if raw.starts_with('\'') || raw.starts_with('"') {
        return Err(format!(
            "第 {line_no} 行 `// @input:` 定界标签引号未成对闭合: `{raw}`"
        ));
    } else {
        raw
    };

    if unwrapped.is_empty()
        || unwrapped
            .chars()
            .any(|c| c.is_whitespace() || c == '\'' || c == '"')
    {
        return Err(format!(
            "第 {line_no} 行 `// @input:` 定界标签 `{raw}` 不能包含空白或嵌套引号"
        ));
    }
    Ok(unwrapped.to_string())
}

/// 校验输入块键名是否为合法的非保留 JS 标识符。
fn is_valid_input_name(name: &str) -> bool {
    if name.is_empty() || RESERVED_INPUT_NAMES.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_multiple_heredoc_blocks_and_preserves_line_numbers() {
        let src = "\
// @input: readme <<'END'
Run `npm run ${task}` from C:\\work\\app
\"quoted\" and 'single'
END
const a = inputs.readme;
// @input: cmd <<EOF
echo hi
EOF
text(a + inputs.cmd);";

        let parsed = extract_input_blocks(src).unwrap();
        assert_eq!(
            parsed.inputs.get("readme").map(String::as_str),
            Some("Run `npm run ${task}` from C:\\work\\app\n\"quoted\" and 'single'")
        );
        assert_eq!(
            parsed.inputs.get("cmd").map(String::as_str),
            Some("echo hi")
        );

        // 验证原第 5 行 `const a = inputs.readme;` 与第 9 行 `text(...)` 仍处于完全相同的行号
        let out_lines: Vec<&str> = parsed.code.split('\n').collect();
        assert_eq!(out_lines.len(), src.split('\n').count());
        assert_eq!(out_lines[4], "const a = inputs.readme;");
        assert_eq!(out_lines[8], "text(a + inputs.cmd);");
    }

    #[test]
    fn preserves_trailing_newline_when_empty_line_precedes_tag() {
        let src = "// @input: body <<'END'\nline1\n\nEND\ntext(inputs.body);";
        let parsed = extract_input_blocks(src).unwrap();
        assert_eq!(
            parsed.inputs.get("body").map(String::as_str),
            Some("line1\n")
        );
    }

    #[test]
    fn rejects_unclosed_duplicate_and_reserved_input_blocks() {
        assert!(extract_input_blocks("// @input: body <<'END'\nunclosed").is_err());
        assert!(
            extract_input_blocks(
                "// @input: a <<'END'\n1\nEND\n// @input: a <<'END'\n2\nEND\ntext(1);"
            )
            .is_err()
        );
        assert!(extract_input_blocks("// @input: __proto__ <<'END'\n1\nEND\ntext(1);").is_err());
        assert!(extract_input_blocks("// @input: bad-name <<'END'\n1\nEND\ntext(1);").is_err());
    }
}
