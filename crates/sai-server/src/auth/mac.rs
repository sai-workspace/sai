//! 【远程网关】【密码学摘要与证明】提供随机 URL 安全令牌生成、SHA-256 摘要、
//! 常量时间比较与 HMAC-SHA256 设备所有权证明（用于局域网地址重定位与公网变更签名）。

use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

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

/// 使用设备令牌哈希作为密钥，对给定消息计算 HMAC-SHA256（Base64URL 无填充）。
/// 手机端用本地保存的明文 Token 先算 `sha256_hex(token)` 即可独立验签，无需在局域网暴露明文凭据。
///
/// 参数:
/// - `token_hash`: 服务端持久化存储的 `sha256_hex(token)`
/// - `message`: 待签名的规范化消息正文
///
/// 返回:
/// - Base64URL 编码的 HMAC-SHA256 签名串
pub fn device_mac(token_hash: &str, message: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(token_hash.as_bytes())
        .expect("HMAC-SHA256 接受任意长度密钥");
    mac.update(message.as_bytes());
    let tag = mac.finalize().into_bytes();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(tag)
}

/// 构造局域网重定位接口（`/api/v1/public-access/locate`）的 HMAC 签名消息。
///
/// 参数:
/// - `nonce`: 客户端生成的随机防重放串
/// - `public_url`: 已验证可达的公网 HTTPS Origin
///
/// 返回:
/// - 规范化签名原文
pub fn locate_mac_message(nonce: &str, public_url: &str) -> String {
    format!("sai-locate\n{nonce}\n{public_url}")
}

/// 构造公网域名变更推送通告的 HMAC 签名消息。
///
/// 参数:
/// - `public_url`: 新的已验证公网 HTTPS Origin
///
/// 返回:
/// - 规范化签名原文
pub fn origin_update_mac_message(public_url: &str) -> String {
    format!("sai-host-url\n{public_url}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_hmac_are_deterministic_and_constant_time() {
        let h = sha256_hex("native_test_token");
        assert_eq!(h.len(), 64);
        assert!(ct_eq(&h, &sha256_hex("native_test_token")));
        assert!(!ct_eq(&h, &sha256_hex("native_other_token")));

        let msg = locate_mac_message("nonce-12345678901234", "https://demo.trycloudflare.com");
        let sig1 = device_mac(&h, &msg);
        let sig2 = device_mac(&h, &msg);
        assert_eq!(sig1, sig2);
        assert!(!sig1.is_empty());
    }
}
