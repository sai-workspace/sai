//! 【微信接入】【入站消息与媒体解密】解析 iLink 入站消息 JSON，并下载/AES-128-ECB 解密微信图片与附件。

use std::path::PathBuf;
use std::time::Duration;

use aes::cipher::{BlockDecryptMut, KeyInit, block_padding::Pkcs7};
use anyhow::{Context, Result, bail};
use base64::Engine;
use serde_json::Value;

use crate::clipboard::LoadedImage;

use super::client::WechatClient;

const MAX_INBOUND_MEDIA_BYTES: usize = 32 * 1024 * 1024;
const MEDIA_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MEDIA_DOWNLOAD_ATTEMPTS: usize = 2;

type Aes128EcbDecryptor = ecb::Decryptor<aes::Aes128>;

/// 入站媒体类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundMediaKind {
    Image,
    Voice,
    Video,
    File,
}

/// 入站媒体下载描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMediaDownload {
    pub full_url: Option<String>,
    pub encrypt_query_param: Option<String>,
    pub aes_key: Option<String>,
}

/// 单条解析出的微信入站媒体项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMediaItem {
    pub kind: InboundMediaKind,
    pub name: Option<String>,
    pub download: Option<InboundMediaDownload>,
}

/// 解析后的原始微信入站消息（未做任何提示词包装，严格保留用户原文本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInboundMessage {
    pub from_user_id: String,
    pub context_token: Option<String>,
    pub text: String,
    pub media: Vec<InboundMediaItem>,
}

/// 下载解密后的入站附件结果。
#[derive(Debug, Clone)]
pub struct DownloadedAttachment {
    pub path: PathBuf,
    pub image: Option<LoadedImage>,
}

/// 【微信接入】【解析入站消息】从 `getupdates` 单条 `msgs[i]` 提取用户原始文本与媒体引用。
///
/// 参数:
/// - `message`: iLink 单条消息 JSON
///
/// 返回:
/// - 属于用户入站消息且包含文本或媒体时返回 `Some(RawInboundMessage)`
pub fn parse_inbound_message(message: &Value) -> Option<RawInboundMessage> {
    if message.get("message_type").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    let from_user_id = message
        .get("from_user_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())?
        .to_string();
    let context_token = message
        .get("context_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned);
    let items = message
        .get("item_list")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let text = extract_text_from_items(items);
    let media: Vec<InboundMediaItem> = items.iter().filter_map(extract_media_from_item).collect();
    if text.is_empty() && media.is_empty() {
        return None;
    }
    Some(RawInboundMessage {
        from_user_id,
        context_token,
        text,
        media,
    })
}

/// 【微信接入】【下载并解密媒体】从微信 CDN 下载密文、执行 AES-128-ECB 解密并落盘缓存。
///
/// 参数:
/// - `client`: 微信 iLink 客户端
/// - `item`: 入站媒体项描述
///
/// 返回:
/// - 落盘路径及图片类型的 `LoadedImage`（供原生 ACP 图像载荷使用）
pub async fn download_inbound_media(
    client: &WechatClient,
    item: &InboundMediaItem,
) -> Result<DownloadedAttachment> {
    let download = item
        .download
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("微信媒体缺少可下载参数"))?;
    let url = resolve_download_url(client, download)?;
    // 1. 拉取 CDN 字节流并做超时、瞬时重试与体积上限防护，避免慢下载永久卡死长轮询
    let mut last_err = None;
    let mut resp = None;
    for attempt in 0..MEDIA_DOWNLOAD_ATTEMPTS {
        match client
            .http()
            .get(&url)
            .timeout(MEDIA_DOWNLOAD_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => {
                resp = Some(r);
                break;
            }
            Err(err) if attempt + 1 < MEDIA_DOWNLOAD_ATTEMPTS => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(err) => {
                last_err = Some(err);
                break;
            }
        }
    }
    let resp = match resp {
        Some(r) => r,
        None => {
            return Err(last_err.unwrap()).context("下载微信附件失败");
        }
    };
    if !resp.status().is_success() {
        bail!("下载微信附件返回 HTTP {}", resp.status());
    }
    if let Some(len) = resp.content_length()
        && len > MAX_INBOUND_MEDIA_BYTES as u64
    {
        bail!("微信附件超过 32MB 上限");
    }
    let mut bytes = resp.bytes().await.context("读取微信附件内容失败")?.to_vec();
    if bytes.len() > MAX_INBOUND_MEDIA_BYTES {
        bail!("微信附件超过 32MB 上限");
    }

    // 2. 若携带 AES 密钥则执行 AES-128-ECB PKCS7 解密
    if let Some(aes_key) = download.aes_key.as_deref() {
        let key = parse_aes_key(aes_key)?;
        bytes = decrypt_aes_ecb(&bytes, &key)?;
    }

    // 3. 识别 MIME 与文件名并写入本地缓存目录
    let detected_img_mime = detect_image_mime(&bytes);
    let mime = detected_img_mime
        .map(String::from)
        .or_else(|| {
            item.name.as_deref().map(|n| {
                mime_guess::from_path(n)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_string()
            })
        })
        .unwrap_or_else(|| match item.kind {
            InboundMediaKind::Image => "image/png".to_string(),
            InboundMediaKind::Voice => "audio/silk".to_string(),
            InboundMediaKind::Video => "video/mp4".to_string(),
            InboundMediaKind::File => "application/octet-stream".to_string(),
        });
    let file_name = item
        .name
        .clone()
        .unwrap_or_else(|| default_file_name(item.kind, &mime));
    let saved_path = save_inbound_bytes(&file_name, &bytes)?;

    let image = if item.kind == InboundMediaKind::Image || detected_img_mime.is_some() {
        let img_mime = detected_img_mime.unwrap_or("image/png").to_string();
        let base64_data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Some(LoadedImage {
            mime_type: img_mime,
            byte_len: bytes.len(),
            base64_data,
            path: Some(saved_path.clone()),
        })
    } else {
        None
    };

    Ok(DownloadedAttachment {
        path: saved_path,
        image,
    })
}

fn extract_text_from_items(items: &[Value]) -> String {
    for item in items {
        let kind = item.get("type").and_then(Value::as_i64);
        if kind == Some(1)
            && let Some(text) = item
                .get("text_item")
                .and_then(|v| v.get("text"))
                .and_then(Value::as_str)
        {
            return text.trim().to_string();
        }
        if kind == Some(3)
            && let Some(text) = item
                .get("voice_item")
                .and_then(|v| v.get("text"))
                .and_then(Value::as_str)
        {
            return text.trim().to_string();
        }
    }
    String::new()
}

fn extract_media_from_item(item: &Value) -> Option<InboundMediaItem> {
    match item.get("type").and_then(Value::as_i64)? {
        2 => {
            let img = item.get("image_item")?;
            let download = media_download(img, first_string(img, &["url"]), image_aes_key(img));
            download.as_ref()?;
            Some(InboundMediaItem {
                kind: InboundMediaKind::Image,
                name: None,
                download,
            })
        }
        3 => {
            let voice = item.get("voice_item")?;
            let download = media_download(voice, None, None);
            download.as_ref()?;
            Some(InboundMediaItem {
                kind: InboundMediaKind::Voice,
                name: None,
                download,
            })
        }
        4 => {
            let file = item.get("file_item")?;
            let download = media_download(file, None, None);
            download.as_ref()?;
            Some(InboundMediaItem {
                kind: InboundMediaKind::File,
                name: first_string(file, &["file_name"]),
                download,
            })
        }
        5 => {
            let video = item.get("video_item")?;
            let download = media_download(video, None, None);
            download.as_ref()?;
            Some(InboundMediaItem {
                kind: InboundMediaKind::Video,
                name: None,
                download,
            })
        }
        _ => None,
    }
}

fn media_download(
    value: &Value,
    direct_url: Option<String>,
    aes_key: Option<String>,
) -> Option<InboundMediaDownload> {
    let media = value.get("media");
    let full_url = direct_url.or_else(|| media.and_then(|m| first_string(m, &["full_url"])));
    let encrypt_query_param = media.and_then(|m| first_string(m, &["encrypt_query_param"]));
    let aes_key = aes_key.or_else(|| media.and_then(|m| first_string(m, &["aes_key"])));
    if full_url.is_none() && encrypt_query_param.is_none() {
        return None;
    }
    Some(InboundMediaDownload {
        full_url,
        encrypt_query_param,
        aes_key,
    })
}

fn image_aes_key(image: &Value) -> Option<String> {
    let hex_key = first_string(image, &["aeskey"])?;
    let bytes = hex::decode(hex_key).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn first_string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| value.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn resolve_download_url(client: &WechatClient, dl: &InboundMediaDownload) -> Result<String> {
    if let Some(url) = dl
        .full_url
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(url.to_string());
    }
    let param = dl
        .encrypt_query_param
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow::anyhow!("微信媒体缺少下载参数"))?;
    Ok(format!(
        "{}/download?encrypted_query_param={}",
        client.cdn_base_url().trim_end_matches('/'),
        urlencoding::encode(param)
    ))
}

pub(crate) fn parse_aes_key(aes_key: &str) -> Result<[u8; 16]> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(aes_key)
        .context("微信媒体 AES key 不是有效的 base64")?;
    let raw = if decoded.len() == 16 {
        decoded
    } else if decoded.len() == 32 && decoded.iter().all(u8::is_ascii_hexdigit) {
        hex::decode(std::str::from_utf8(&decoded)?).context("微信媒体 AES key 不是有效的 hex")?
    } else {
        bail!("微信媒体 AES key 长度非法：{} 字节", decoded.len());
    };
    raw.try_into()
        .map_err(|v: Vec<u8>| anyhow::anyhow!("微信媒体 AES key 长度非法：{} 字节", v.len()))
}

pub(crate) fn decrypt_aes_ecb(bytes: &[u8], key: &[u8; 16]) -> Result<Vec<u8>> {
    Aes128EcbDecryptor::new(key.into())
        .decrypt_padded_vec_mut::<Pkcs7>(bytes)
        .map_err(|err| anyhow::anyhow!("微信媒体 AES 解密失败：{err}"))
}

fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

fn default_file_name(kind: InboundMediaKind, mime: &str) -> String {
    let stem = match kind {
        InboundMediaKind::Image => "image",
        InboundMediaKind::Voice => "voice",
        InboundMediaKind::Video => "video",
        InboundMediaKind::File => "file",
    };
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "video/mp4" => "mp4",
        "audio/silk" => "silk",
        _ => "bin",
    };
    format!("{stem}.{ext}")
}

fn save_inbound_bytes(name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let dir = crate::paths::wechat_inbound_dir()
        .join(chrono::Local::now().format("%Y%m%d").to_string());
    std::fs::create_dir_all(&dir)?;
    let safe = sanitize_file_name(name);
    let path = dir.join(format!(
        "{}-{}-{}",
        chrono::Utc::now().timestamp_millis(),
        rand::random::<u16>(),
        safe
    ));
    std::fs::write(&path, bytes)?;
    Ok(path)
}

fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::wechat::media::encrypt_aes_ecb;

    #[test]
    fn parses_text_and_image_messages_without_altering_text() {
        let msg = parse_inbound_message(&json!({
            "message_type": 1,
            "from_user_id": "u1",
            "context_token": "tok1",
            "item_list": [
                { "type": 1, "text_item": { "text": "  原始问题  " } },
                { "type": 2, "image_item": { "url": "https://cdn.example/a.png" } }
            ]
        }))
        .unwrap();
        assert_eq!(msg.from_user_id, "u1");
        assert_eq!(msg.text, "原始问题");
        assert_eq!(msg.media.len(), 1);
        assert_eq!(msg.media[0].kind, InboundMediaKind::Image);
    }

    #[test]
    fn roundtrips_aes_128_ecb_and_key_formats() {
        let key = [0x42u8; 16];
        let raw_b64 = base64::engine::general_purpose::STANDARD.encode(key);
        let hex_b64 = base64::engine::general_purpose::STANDARD.encode(hex::encode(key));
        assert_eq!(parse_aes_key(&raw_b64).unwrap(), key);
        assert_eq!(parse_aes_key(&hex_b64).unwrap(), key);

        let plain = b"hello wechat media";
        let cipher = encrypt_aes_ecb(plain, &key);
        assert_eq!(decrypt_aes_ecb(&cipher, &key).unwrap(), plain);
    }
}
