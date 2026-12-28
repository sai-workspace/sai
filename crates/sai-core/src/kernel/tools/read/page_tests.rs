//! 【文件工具】【分页回归】校验短读、超长行、边界换行和异常编码行为。

use super::page::Page;
use crate::kernel::tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};
use serde_json::json;
use std::io::{Cursor, Read};

/// 【文件工具】【分页边界】验证空文件、末行、回车和非首行读取结果。
#[test]
fn page_preserves_line_boundaries_and_limits() {
    for (input, offset, limit, expected) in [
        ("", 1, 1, ""),
        ("first\n", 2, 1, ""),
        (
            "first\r\nsecond",
            1,
            1,
            "first\r\n\n[1 more lines in file. Use offset=2 to continue.]",
        ),
        ("a\nb\n", 2, 2, "b\n"),
        ("a\nb\n", 2, u64::MAX, "b\n"),
        (
            "a\nb",
            0,
            0,
            "a\n\n[1 more lines in file. Use offset=2 to continue.]",
        ),
    ] {
        let out = Page::new(&json!({"offset":offset,"limit":limit}))
            .read(input.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(out.display_output, expected);
    }
    assert!(
        Page::new(&json!({"offset":3}))
            .read("a\n".as_bytes())
            .unwrap()
            .unwrap()
            .is_error
    );
}

/// 【文件工具】【字符边界】跨多次短读的字符和损坏字节应与完整有损解码相同。
#[test]
fn page_decodes_short_reads_and_checks_binary_prefix() {
    let raw = "标题\n中文"
        .as_bytes()
        .iter()
        .copied()
        .chain([0xff, 0xe4, 0xb8])
        .collect::<Vec<_>>();
    let short = (&raw[..1]).chain(&raw[1..2]).chain(Cursor::new(&raw[2..]));
    let result = Page::new(&json!({})).read(short).unwrap().unwrap();
    assert_eq!(result.display_output, String::from_utf8_lossy(&raw));
    assert!(
        Page::new(&json!({}))
            .read(&b"text\0rest"[..])
            .unwrap()
            .is_none()
    );
    let mut data = vec![b'a'; 8192];
    data.push(0);
    assert!(
        Page::new(&json!({}))
            .read(data.as_slice())
            .unwrap()
            .is_some()
    );
}

/// 【文件工具】【验证上限】长行只保留合法字符，超出行限制时仍统计未显示的行。
#[test]
fn page_bounds_long_lines_and_counts_unseen_tail() {
    let line = "测".repeat(DEFAULT_MAX_BYTES * 8);
    let output = Page::new(&json!({}))
        .read(line.as_bytes())
        .unwrap()
        .unwrap();
    assert!(
        output
            .display_output
            .starts_with(&line[..DEFAULT_MAX_BYTES / 3 * 3])
    );
    assert!(output.display_output.contains("bytes limit"));
    let text = "a\n".repeat(DEFAULT_MAX_LINES + 3);
    let output = Page::new(&json!({}))
        .read(text.as_bytes())
        .unwrap()
        .unwrap();
    assert!(
        output
            .display_output
            .contains("Showing lines 1-2000 of 2004 (lines limit")
    );
}
