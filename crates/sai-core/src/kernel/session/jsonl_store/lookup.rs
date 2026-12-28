//! 【会话管理】【历史定位】按完整 ID 或唯一前缀恢复，区分本地未命中与历史读取失败。

use std::fs::{self, DirEntry, FileType};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::{
    JsonlSessionStore, ResumeSnapshot, SessionTree, encode_cwd_bucket, read_session_header,
    sanitize_filename,
};

impl JsonlSessionStore {
    /// 【会话管理】【恢复会话】按 session_id 和优先工作目录 cwd_hint 加载文件及会话树，未命中时报错。
    pub fn load(&self, session_id: &str, cwd_hint: Option<&str>) -> Result<(PathBuf, SessionTree)> {
        self.load_if_found(session_id, cwd_hint)?
            .with_context(|| format!("未找到内置会话: {}", session_id.trim()))
    }

    /// 【会话管理】【探测历史】按 session_id 和 cwd_hint 定位历史，仅确认没有本地匹配时返回空。
    ///
    /// 命中时返回文件路径和会话树；前缀歧义、候选损坏或 I/O 失败时返回错误。
    pub fn load_if_found(
        &self,
        session_id: &str,
        cwd_hint: Option<&str>,
    ) -> Result<Option<(PathBuf, SessionTree)>> {
        Ok(self
            .snapshot_if_found(session_id, cwd_hint)?
            .map(|s| s.unpack(self)))
    }

    /// 【会话管理】【定位快照】按 session_id 和 cwd_hint 读取已校验的会话，未匹配时返回空值。
    pub fn snapshot_if_found(
        &self,
        session_id: &str,
        cwd_hint: Option<&str>,
    ) -> Result<Option<ResumeSnapshot>> {
        let target = session_id.trim();
        ensure!(!target.is_empty(), "会话 ID 不能为空");
        let file_id = sanitize_filename(target);
        let hinted = cwd_hint
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
            .map(|cwd| self.root.join(encode_cwd_bucket(cwd)));

        // 1. 【会话管理】【精确恢复】优先核实提示目录中的常规文件名，避免扫描其他项目
        if let Some(dir) = &hinted {
            let suffix = format!("_{file_id}.jsonl");
            for item in entries(dir)? {
                let entry = item?;
                let path = entry.path();
                if entry.file_name().to_string_lossy().ends_with(&suffix)
                    && path.is_file()
                    && read_session_header(&path).is_ok_and(|header| header.id == target)
                {
                    return ResumeSnapshot::read(path, target).map(Some);
                }
            }
        }

        // 2. 【会话管理】【核对前缀】按会话头识别改名文件，完整匹配优先于前缀和损坏记录
        let mut matched: Option<(PathBuf, String)> = None;
        let mut ambiguous = false;
        let mut unreadable = None;
        for dir in self.lookup_dirs(hinted)? {
            for item in entries(&dir)? {
                let entry = item?;
                let path = entry.path();
                if path.extension().is_none_or(|ext| ext != "jsonl") {
                    continue;
                }
                if !entry_type(&entry)?.is_file() {
                    continue;
                }
                let header = match read_session_header(&path) {
                    Ok(header) => header,
                    Err(error) => {
                        if filename_matches_prefix(&path, &file_id)
                            || error.downcast_ref::<io::Error>().is_some()
                        {
                            unreadable.get_or_insert(error);
                        }
                        continue;
                    }
                };
                if header.id == target {
                    return ResumeSnapshot::read(path, target).map(Some);
                }
                if header.id.starts_with(target) {
                    if let Some((_, previous)) = &matched {
                        ambiguous |= previous != &header.id;
                    } else {
                        matched = Some((path, header.id));
                    }
                }
            }
        }
        ensure!(
            !ambiguous,
            "会话前缀 `{target}` 匹配多个会话，请提供更长的前缀或完整 ID"
        );
        if let Some(error) = unreadable {
            return Err(error);
        }
        matched
            .map(|(path, id)| ResumeSnapshot::read(path, &id))
            .transpose()
    }

    /// 【会话管理】【查找分桶】返回优先目录 hinted 和它以外的历史目录，检查失败时返回错误。
    fn lookup_dirs(&self, hinted: Option<PathBuf>) -> Result<Vec<PathBuf>> {
        let mut dirs: Vec<_> = hinted.into_iter().collect();
        for item in entries(&self.root)? {
            let entry = item?;
            let path = entry.path();
            if dirs.first() == Some(&path) {
                continue;
            }
            if entry_type(&entry)?.is_dir() {
                dirs.push(path);
            }
        }
        Ok(dirs)
    }
}

/// 【会话管理】【读取目录】遍历 dir 中的项目，目录缺失返回空，其他错误保留路径。
fn entries(dir: &Path) -> Result<impl Iterator<Item = Result<DirEntry>>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => Some(entries),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && fs::symlink_metadata(dir)
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            None
        }
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取会话目录 {}", dir.display()));
        }
    };
    Ok(entries
        .into_iter()
        .flatten()
        .map(|entry| entry.with_context(|| format!("无法读取会话目录 {} 的项目", dir.display()))))
}

/// 【会话管理】【检查文件类型】返回 entry 指向的实际类型，保留无法检查文件和链接的错误。
fn entry_type(entry: &DirEntry) -> Result<FileType> {
    let error_context = || format!("无法检查 {}", entry.path().display());
    let kind = entry.file_type().with_context(error_context)?;
    if kind.is_symlink() {
        return fs::metadata(entry.path())
            .map(|metadata| metadata.file_type())
            .with_context(error_context);
    }
    Ok(kind)
}

/// 【会话管理】【识别损坏候选】按 path 的常规文件名判断是否可能属于 prefix，仅用于判断是否应保留错误。
fn filename_matches_prefix(path: &Path, prefix: &str) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.split_once('_'))
        .is_some_and(|(_, id)| id.starts_with(prefix))
}
