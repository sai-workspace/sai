//! 【远程网关】【密码学摘要】提供随机 URL 安全令牌生成、SHA-256 摘要与常量时间比较。

use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// 生成指定字节长度的密码学安全随机 Base64URL（无填充）字符串。
///
/// 参数:
/// - `num_bytes`: 随机字节数（默认推荐 32 字节 = 256 bit）
///
/// 返回:
/// - Base64URL 编码的随机秘密串
pub fn random_secret(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf)
}

/// 计算字符串的 SHA-256 小写十六进制摘要（64 字符）。
///
/// 参数:
/// - `value`: 原始明文字符串
///
/// 返回:
/// - 64 位小写十六进制 SHA-256 摘要
pub fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}

/// 常量时间比较两个字符串是否完全相等，防止时序侧信道泄露。
///
/// 参数:
/// - `a`: 左侧字符串
/// - `b`: 右侧字符串
///
/// 返回:
/// - 字节内容完全一致时返回 `true`
pub fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}
