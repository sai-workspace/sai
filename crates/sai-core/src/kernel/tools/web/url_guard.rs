//! 【内置内核】【网络 URL 合法性校验与 SSRF 守卫】统一校验 `web_fetch` 目标 URL：
//! 1. 仅允许 `http://` 与 `https://`、必须含有效主机名、长度不超过 8192 字符且禁止内嵌用户名/密码；
//! 2. 面向本地直连 `direct_http` 提供主机名与 IP 的私网/回环/链路本地/云元数据段拦截，防止 SSRF 探测。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use reqwest::Url;

/// 与 DeepSeek Fetch API 对齐的最大 URL 字符长度上限。
pub const MAX_FETCH_URL_CHARS: usize = 8_192;

/// 【内置内核】【校验远程抓取 URL】确保协议为 `http`/`https`、有主机名、无内嵌凭据且未超长。
///
/// 参数:
/// - `raw`: 原始输入 URL 字符串
///
/// 返回:
/// - 校验通过返回解析后的 [`reqwest::Url`]，否则返回可读中文错误
pub fn validate_fetch_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url 不能为空".into());
    }
    if trimmed.chars().count() > MAX_FETCH_URL_CHARS {
        return Err(format!(
            "url 长度超出最大限制 ({MAX_FETCH_URL_CHARS} 字符)"
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|e| format!("无效的 URL `{trimmed}`: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "仅支持 http/https URL，拒绝协议 `{other}://`"
            ));
        }
    }
    if parsed.host_str().is_none() {
        return Err("URL 缺少有效主机名".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("出于安全规范，URL 禁止包含内嵌用户名或密码".into());
    }
    Ok(parsed)
}

/// 【内置内核】【校验本地直连 URL 安全性】在基础 URL 校验之外，拦截 localhost 与内网/保留 IP 段防止 SSRF。
///
/// 参数:
/// - `url`: 已通过基础校验的 URL
///
/// 返回:
/// - 若目标为主机名安全或公网 IP 返回 `Ok(())`，命中私网或保留地址返回 `Err(String)`
pub fn ensure_public_http_target(url: &Url) -> Result<(), String> {
    let Some(host) = url.host_str() else {
        return Err("URL 缺少主机名".into());
    };
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return Err(format!("拒绝直连本地或内网域名 `{host}`（SSRF 保护）"));
    }

    let stripped = lower.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = stripped.parse::<IpAddr>()
        && !is_public_ip(ip)
    {
        return Err(format!("拒绝直连私网、回环或保留 IP 地址 `{ip}`（SSRF 保护）"));
    }
    Ok(())
}

/// 判断给定 IP 地址是否属于公网可路由地址（过滤回环、私网、链路本地、CGNAT、文档段与未指定地址）。
///
/// 参数:
/// - `ip`: 待检查的 IPv4 或 IPv6 地址
///
/// 返回:
/// - 属于公网地址返回 `true`，命中任意内网/保留段返回 `false`
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
    {
        return false;
    }
    // 排除 0.0.0.0/8、100.64.0.0/10（CGNAT）与 240.0.0.0/4 保留段
    if a == 0 || (a == 100 && (64..=127).contains(&b)) || a >= 240 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg0 = ip.segments()[0];
    // 排除 Unique Local (fc00::/7) 与 Link-Local (fe80::/10)
    if (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80 {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_scheme_credentials_and_blocks_ssrf_targets() {
        assert!(validate_fetch_url("https://api-docs.deepseek.com/guides/search/").is_ok());
        assert!(validate_fetch_url("file:///etc/passwd").is_err());
        assert!(validate_fetch_url("https://user:pass@example.com").is_err());
        assert!(validate_fetch_url(&format!("https://example.com/{}", "a".repeat(8200))).is_err());

        for blocked in [
            "http://localhost:8080/admin",
            "http://127.0.0.1/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/",
            "http://192.168.1.1/",
            "http://[::1]:3000/",
        ] {
            let parsed = validate_fetch_url(blocked).unwrap();
            assert!(
                ensure_public_http_target(&parsed).is_err(),
                "expected SSRF block for {blocked}"
            );
        }

        let public_url = validate_fetch_url("https://93.184.216.34/doc").unwrap();
        assert!(ensure_public_http_target(&public_url).is_ok());
    }
}
