//! 【微信接入】【出站媒体发送】本地文件校验、AES-128-ECB 加密、CDN 上传与图片/视频/文件消息投递。

use std::path::{Path, PathBuf};
use std::time::Duration;

use aes::cipher::{BlockEncryptMut, KeyInit, block_padding::Pkcs7};
use anyhow::{Context, Result, bail};
use base64::Engine;
use rand::RngCore;
use serde_json::{Value, json};

use super::client::WechatClient;

const MAX_OUTBOUND_MEDIA_BYTES: u64 = 100 * 1024 * 1024;
const UPLOAD_MEDIA_IMAGE: i64 = 1;
const UPLOAD_MEDIA_VIDEO: i64 = 2;
const UPLOAD_MEDIA_FILE: i64 = 3;
const CDN_UPLOAD_RETRIES: usize = 3;

type Aes128EcbEncryptor = ecb::Encryptor<aes::Aes128>;

/// 微信出站媒体发送类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundMediaKind {
    Image,
    Video,
    File,
}

impl OutboundMediaKind {
    /// 按文件扩展名/MIME 自动推断最合适的微信发送类型。
    ///
    /// 参数:
    /// - `path`: 待发送文件路径
    ///
    /// 返回:
    /// - 图片返回 `Image`，视频返回 `Video`，其余返回 `File`
    pub fn infer_from_path(path: &Path) -> Self {
        let mime = mime_guess::from_path(path)
            .first_or_octet_stream()
            .essence_str()
            .to_ascii_lowercase();
        if mime.starts_with("image/") {
            Self::Image
        } else if mime.starts_with("video/") {
            Self::Video
        } else {
            Self::File
        }
    }

    /// 解析 CLI `--kind` 参数（支持 `auto` / `file` / `image` / `video`）。
    ///
    /// 参数:
    /// - `raw`: 用户传入的类型字符串
    /// - `path`: 文件路径（`auto` 时用于自动推断）
    ///
    /// 返回:
    /// - 解析后的 `OutboundMediaKind`
    pub fn parse_or_infer(raw: &str, path: &Path) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::infer_from_path(path)),
            "file" => Ok(Self::File),
            "image" | "img" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            other => bail!("不支持的媒体类型 `{other}`，可选值：auto | file | image | video"),
        }
    }
}

struct UploadedMedia {
    download_param: String,
    aes_key: [u8; 16],
    raw_size: usize,
    cipher_size: usize,
}

/// 【微信接入】【发送本地文件】校验本地文件、加密上传至微信 CDN 并投递给指定接收人。
///
/// 参数:
/// - `client`: 微信 iLink 客户端
/// - `to_user_id`: 接收方微信用户 ID
/// - `context_token`: 可选上下文 token
/// - `path`: 本地文件路径
/// - `caption`: 可选随附文字说明
/// - `kind`: 发送类型（图片 / 视频 / 文件）
///
/// 返回:
/// - 发送成功的 `client_id`
pub async fn send_local_media(
    client: &WechatClient,
    to_user_id: &str,
    context_token: Option<&str>,
    path: &Path,
    caption: Option<&str>,
    kind: OutboundMediaKind,
) -> Result<String> {
    // 1. 规范化路径并校验文件存在性、大小及类型
    let resolved = validate_media_file(path, kind)?;
    let bytes = std::fs::read(&resolved)
        .with_context(|| format!("读取待发送文件失败：{}", resolved.display()))?;
    let file_name = resolved
        .file_name()
        .and_then(|v| v.to_str())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("file")
        .to_string();

    // 2. 生成随机 AES-128 密钥并加密上传至微信 CDN
    let uploaded = upload_media(client, to_user_id, &bytes, kind).await?;

    // 3. 若附带说明文本先发文本，再发送对应媒体消息项
    if let Some(text) = caption.filter(|v| !v.trim().is_empty()) {
        client.send_text(to_user_id, text, context_token).await?;
    }
    let item = build_media_item(kind, &file_name, &uploaded);
    client
        .send_message_item(to_user_id, item, context_token)
        .await
}

fn validate_media_file(path: &Path, kind: OutboundMediaKind) -> Result<PathBuf> {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let meta = std::fs::metadata(&resolved)
        .with_context(|| format!("文件不存在或不可访问：{}", resolved.display()))?;
    if !meta.is_file() {
        bail!("目标路径不是普通文件：{}", resolved.display());
    }
    if meta.len() > MAX_OUTBOUND_MEDIA_BYTES {
        bail!(
            "文件体积超过微信 100MB 限制（{} 字节）：{}",
            meta.len(),
            resolved.display()
        );
    }
    let mime = mime_guess::from_path(&resolved)
        .first_or_octet_stream()
        .essence_str()
        .to_ascii_lowercase();
    match kind {
        OutboundMediaKind::Image if !mime.starts_with("image/") => {
            bail!("--kind image 仅支持图片文件：{}", resolved.display());
        }
        OutboundMediaKind::Video if !mime.starts_with("video/") => {
            bail!("--kind video 仅支持视频文件：{}", resolved.display());
        }
        _ => Ok(resolved),
    }
}

async fn upload_media(
    client: &WechatClient,
    to_user_id: &str,
    bytes: &[u8],
    kind: OutboundMediaKind,
) -> Result<UploadedMedia> {
    let mut aes_key = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut aes_key);
    let mut file_key_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut file_key_bytes);
    let file_key = hex::encode(file_key_bytes);
    let raw_size = bytes.len();
    let cipher_size = aes_ecb_padded_size(raw_size);
    let raw_md5 = format!("{:x}", md5::compute(bytes));

    let upload_resp = client
        .get_upload_url(json!({
            "filekey": file_key,
            "media_type": upload_media_type(kind),
            "to_user_id": to_user_id,
            "rawsize": raw_size,
            "rawfilemd5": raw_md5,
            "filesize": cipher_size,
            "no_need_thumb": true,
            "aeskey": hex::encode(aes_key),
        }))
        .await?;

    let encrypted = encrypt_aes_ecb(bytes, &aes_key);
    let download_param =
        upload_encrypted_bytes(client, &upload_resp, &file_key, &encrypted).await?;
    Ok(UploadedMedia {
        download_param,
        aes_key,
        raw_size,
        cipher_size: encrypted.len(),
    })
}

async fn upload_encrypted_bytes(
    client: &WechatClient,
    upload_resp: &Value,
    file_key: &str,
    encrypted: &[u8],
) -> Result<String> {
    let url = resolve_upload_url(client, upload_resp, file_key)?;
    let mut last_err = None;
    for attempt in 1..=CDN_UPLOAD_RETRIES {
        let resp = client
            .http()
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(encrypted.to_vec())
            .send()
            .await;
        match resp {
            Ok(r) if r.status().as_u16() == 200 => {
                return r
                    .headers()
                    .get("x-encrypted-param")
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned)
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| anyhow::anyhow!("微信 CDN 上传响应缺少 x-encrypted-param"));
            }
            Ok(r) if r.status().is_client_error() => {
                let st = r.status();
                let body = r.text().await.unwrap_or_default();
                bail!("微信 CDN 上传失败 HTTP {st}: {body}");
            }
            Ok(r) => {
                last_err = Some(anyhow::anyhow!("微信 CDN 上传返回 HTTP {}", r.status()));
            }
            Err(err) => {
                last_err = Some(anyhow::anyhow!("微信 CDN 上传请求异常：{err}"));
            }
        }
        if attempt < CDN_UPLOAD_RETRIES {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("微信 CDN 上传失败")))
}

fn resolve_upload_url(
    client: &WechatClient,
    upload_resp: &Value,
    file_key: &str,
) -> Result<String> {
    if let Some(full) = upload_resp
        .get("upload_full_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(full.to_string());
    }
    let param = upload_resp
        .get("upload_param")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("微信 getuploadurl 响应缺少 upload_full_url 与 upload_param")
        })?;
    Ok(format!(
        "{}/upload?encrypted_query_param={}&filekey={}",
        client.cdn_base_url().trim_end_matches('/'),
        urlencoding::encode(param),
        urlencoding::encode(file_key)
    ))
}

fn build_media_item(kind: OutboundMediaKind, file_name: &str, uploaded: &UploadedMedia) -> Value {
    let media = json!({
        "encrypt_query_param": uploaded.download_param,
        "aes_key": encode_media_aes_key(&uploaded.aes_key),
        "encrypt_type": 1,
    });
    match kind {
        OutboundMediaKind::Image => json!({
            "type": 2,
            "image_item": {
                "media": media,
                "mid_size": uploaded.cipher_size,
            }
        }),
        OutboundMediaKind::Video => json!({
            "type": 5,
            "video_item": {
                "media": media,
                "video_size": uploaded.cipher_size,
            }
        }),
        OutboundMediaKind::File => json!({
            "type": 4,
            "file_item": {
                "media": media,
                "file_name": file_name,
                "len": uploaded.raw_size.to_string(),
            }
        }),
    }
}

fn upload_media_type(kind: OutboundMediaKind) -> i64 {
    match kind {
        OutboundMediaKind::Image => UPLOAD_MEDIA_IMAGE,
        OutboundMediaKind::Video => UPLOAD_MEDIA_VIDEO,
        OutboundMediaKind::File => UPLOAD_MEDIA_FILE,
    }
}

pub(crate) fn aes_ecb_padded_size(raw_size: usize) -> usize {
    (raw_size + 1).div_ceil(16) * 16
}

pub(crate) fn encrypt_aes_ecb(bytes: &[u8], key: &[u8; 16]) -> Vec<u8> {
    Aes128EcbEncryptor::new(key.into()).encrypt_padded_vec_mut::<Pkcs7>(bytes)
}

fn encode_media_aes_key(aes_key: &[u8; 16]) -> String {
    base64::engine::general_purpose::STANDARD.encode(hex::encode(aes_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_media_kind_and_computes_pkcs7_size() {
        assert_eq!(
            OutboundMediaKind::infer_from_path(Path::new("shot.png")),
            OutboundMediaKind::Image
        );
        assert_eq!(
            OutboundMediaKind::infer_from_path(Path::new("clip.mp4")),
            OutboundMediaKind::Video
        );
        assert_eq!(
            OutboundMediaKind::infer_from_path(Path::new("report.pdf")),
            OutboundMediaKind::File
        );
        assert_eq!(aes_ecb_padded_size(0), 16);
        assert_eq!(aes_ecb_padded_size(15), 16);
        assert_eq!(aes_ecb_padded_size(16), 32);
    }
}
