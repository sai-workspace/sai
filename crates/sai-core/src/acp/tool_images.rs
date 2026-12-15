//! ACP 工具事件图片提取器：解析内联 Base64 图像块、`file://` 图片资源及 `rawOutput` 路径。

use std::path::Path;

use serde_json::Value;

use super::parse::decode_acp_cwd;
use super::types::ToolImage;

/// 判断路径扩展名是否属于可预览的栅格图像格式。
pub fn is_supported_image_path(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
    )
}

/// 从任意 ACP `content` 节点（单对象或数组）中提取可预览图片块与本地图片资源（自动去重）。
pub(super) fn extract_content_images(content: &Value) -> Vec<ToolImage> {
    let mut out = Vec::new();
    let mut push_unique = |img: ToolImage| {
        if !out.contains(&img) {
            out.push(img);
        }
    };
    if let Some(arr) = content.as_array() {
        for item in arr {
            extract_single_content_image(item, &mut push_unique);
        }
    } else if content.is_object() {
        extract_single_content_image(content, &mut push_unique);
    }
    out
}

fn extract_single_content_image(item: &Value, push_unique: &mut impl FnMut(ToolImage)) {
    let block = if item["type"].as_str() == Some("content") && item["content"].is_object() {
        &item["content"]
    } else {
        item
    };
    if block["type"].as_str() == Some("image") {
        let data = block["data"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let mime = block["mimeType"]
            .as_str()
            .or_else(|| block["mime_type"].as_str())
            .map(String::from);
        let path = block["uri"]
            .as_str()
            .or_else(|| block["path"].as_str())
            .and_then(uri_or_path_to_local);
        if data.is_some() || path.is_some() {
            push_unique(ToolImage {
                path,
                mime_type: mime,
                base64_data: data,
            });
        }
    } else if block["type"].as_str() == Some("resource")
        && let Some(res) = block.get("resource")
    {
        let mime = res["mimeType"]
            .as_str()
            .or_else(|| res["mime_type"].as_str())
            .unwrap_or("");
        let uri = res["uri"].as_str().unwrap_or("");
        let blob = res["blob"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let local = uri_or_path_to_local(uri);
        let is_img = mime.to_ascii_lowercase().starts_with("image/")
            || local.as_deref().is_some_and(is_supported_image_path);
        if is_img && (blob.is_some() || local.is_some()) {
            push_unique(ToolImage {
                path: local,
                mime_type: (!mime.is_empty()).then(|| mime.to_string()),
                base64_data: blob,
            });
        }
    }
}

/// 从 ACP `tool_call` / `tool_call_update` 报文中提取所有可预览图片（自动去重）。
pub(super) fn extract_tool_images(u: &Value) -> Vec<ToolImage> {
    let mut out = extract_content_images(&u["content"]);
    let mut push_unique = |img: ToolImage| {
        if !out.contains(&img) {
            out.push(img);
        }
    };

    if let Some(raw) = u.get("rawOutput") {
        collect_images_from_json(raw, &mut push_unique);
    }

    out
}

fn uri_or_path_to_local(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if super::tool_norm::strip_prefix_ignore_ascii_case(trimmed, "file://").is_some() {
        return crate::paths::parse_file_uri(trimmed).map(|p| p.to_string_lossy().into_owned());
    }
    Some(decode_acp_cwd(trimmed))
}

fn collect_images_from_json(val: &Value, push: &mut impl FnMut(ToolImage)) {
    if let Some(arr) = val["images"].as_array() {
        for item in arr {
            let path = item["local_path"]
                .as_str()
                .or_else(|| item["path"].as_str())
                .and_then(uri_or_path_to_local);
            let data = item["data"]
                .as_str()
                .or_else(|| item["base64"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let mime = item["mimeType"]
                .as_str()
                .or_else(|| item["mime_type"].as_str())
                .map(String::from);
            if data.is_some()
                || path.as_deref().is_some_and(is_supported_image_path)
            {
                push(ToolImage {
                    path,
                    mime_type: mime,
                    base64_data: data,
                });
            }
        }
    }
    for key in ["image_path", "local_path", "saved_path", "path"] {
        if let Some(p) = val[key].as_str().and_then(uri_or_path_to_local)
            && is_supported_image_path(&p)
        {
            push(ToolImage {
                path: Some(p),
                mime_type: None,
                base64_data: None,
            });
        }
    }
}
