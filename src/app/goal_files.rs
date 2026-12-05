//! 【TUI】【Goal 超长目标与图片附件物化】参考 `openai/codex` `tui/src/goal_files.rs`：
//! 1. 将附加在 `/goal` 命令中的截图/本地图片落盘为 `image-N.<ext>` 并写入路径引用；
//! 2. 当目标正文超过内联阈值时自动落盘为 `goal-objective.md` 并将 objective 改写为读取指令；
//! 3. `/goal edit` 时自动识别文件引用并透明读回完整原文供用户编辑。

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;

use super::PendingImage;

const GOAL_FILE_PREFIX: &str = "Read the goal objective file at ";
const GOAL_FILE_SUFFIX: &str = " before continuing.";
const GOAL_FILE_NAME: &str = "goal-objective.md";

/// 超过该字符数自动物化落盘，避免每次续跑重复消耗大量上下文。
pub const GOAL_INLINE_MATERIALIZE_CHARS: usize = 8_192;

/// 物化超长 Goal 正文与附加图片，返回适合直接持久化到 `ThreadGoal.objective` 的规范文本。
///
/// 参数:
/// - `attachments_root`: 目标附件存放根目录（通常为会话目录下的 `goal-attachments`）
/// - `raw_objective`: 用户输入的原始目标正文
/// - `images`: 随 `/goal` 附加的待发送图片列表
///
/// 返回:
/// - 规范化后的目标文本（必要时已写入磁盘文件并转为路径引用）
pub fn materialize_goal_draft(
    attachments_root: &Path,
    raw_objective: &str,
    images: &[PendingImage],
) -> Result<String, String> {
    let mut objective = raw_objective.trim().to_string();
    if objective.is_empty() && images.is_empty() {
        return Err("目标内容不能为空".into());
    }

    let mut bundle_dir: Option<PathBuf> = None;
    let mut image_lines: Vec<String> = Vec::new();
    for (idx, img) in images.iter().enumerate() {
        let dir = ensure_bundle_dir(attachments_root, &mut bundle_dir)?;
        let ext = extension_for_mime(&img.image.mime_type);
        let file_path = dir.join(format!("image-{}.{ext}", idx + 1));
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&img.image.base64_data)
            .map_err(|e| format!("解码 Goal 图片附件失败：{e}"))?;
        fs::write(&file_path, bytes)
            .map_err(|e| format!("写入 Goal 图片附件失败 ({}): {e}", file_path.display()))?;
        let display = file_path.display().to_string();
        if !img.label.is_empty() && objective.contains(&img.label) {
            objective = objective.replace(&img.label, &format!("image file: {display}"));
        } else {
            image_lines.push(format!("- [Image #{}]: {display}", idx + 1));
        }
    }

    if !image_lines.is_empty() {
        if !objective.is_empty() {
            objective.push_str("\n\n");
        }
        objective.push_str("Referenced image files:\n");
        objective.push_str(&image_lines.join("\n"));
    }

    if objective.chars().count() > GOAL_INLINE_MATERIALIZE_CHARS {
        let dir = ensure_bundle_dir(attachments_root, &mut bundle_dir)?;
        let md_path = dir.join(GOAL_FILE_NAME);
        fs::write(&md_path, objective.as_bytes())
            .map_err(|e| format!("写入超长目标文件失败 ({}): {e}", md_path.display()))?;
        objective = format!("{GOAL_FILE_PREFIX}{}{GOAL_FILE_SUFFIX}", md_path.display());
    }

    Ok(objective)
}

/// 若当前目标正文指向已物化的 `goal-objective.md`，则透明读回文件全文供 `/goal edit` 编辑。
pub fn load_objective_for_edit(objective: &str) -> String {
    let Some(path) = extract_materialized_path(objective) else {
        return objective.to_string();
    };
    fs::read_to_string(path).unwrap_or_else(|_| objective.to_string())
}

/// 从已物化的引用串中提取磁盘路径（未命中时返回 `None`）。
pub fn extract_materialized_path(objective: &str) -> Option<PathBuf> {
    let trimmed = objective.trim();
    let rest = trimmed.strip_prefix(GOAL_FILE_PREFIX)?;
    let path_str = rest.strip_suffix(GOAL_FILE_SUFFIX)?.trim();
    if path_str.is_empty() {
        return None;
    }
    Some(PathBuf::from(path_str))
}

fn ensure_bundle_dir(root: &Path, slot: &mut Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(existing) = slot {
        return Ok(existing.clone());
    }
    let ts = chrono::Utc::now().timestamp_millis();
    let rand_id: u32 = rand::random();
    let dir = root.join(format!("goal-{ts:x}-{rand_id:08x}"));
    fs::create_dir_all(&dir)
        .map_err(|e| format!("无法创建 Goal 附件目录 ({}): {e}", dir.display()))?;
    *slot = Some(dir.clone());
    Ok(dir)
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        _ => "png",
    }
}
