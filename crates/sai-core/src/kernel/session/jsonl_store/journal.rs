//! 【会话存储】【追加日志】完整换行作为批次提交边界；版本升级使用同目录原子替换。

use super::{SessionEntry, SessionHeader, SessionTree};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// 【会话存储】【版本保护】旧程序只接受数字版本，批次会话使用显式版本串，防止旧程序忽略批次继续改写。
pub(crate) mod version {
    use serde::{Deserialize, Deserializer, Serializer};

    /// 【会话存储】【序列化版本】使用 serializer 写入 value，返回序列化结果。
    pub fn serialize<S: Serializer>(value: &u32, serializer: S) -> Result<S::Ok, S::Error> {
        if *value == 4 {
            serializer.serialize_str("4-freehand")
        } else {
            serializer.serialize_u32(*value)
        }
    }

    /// 【会话存储】【读取版本】从 deserializer 读取兼容版本，不认识的格式返回错误。
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match (value.as_str(), value.as_u64()) {
            (Some("4-freehand"), _) => Ok(4),
            (_, Some(v @ 1..=4)) => Ok(v as u32),
            _ => Err(serde::de::Error::custom("不支持的会话格式，禁止降级写入")),
        }
    }
}

/// 【会话存储】【日志恢复】从 bytes 读取完整记录，旧版允许末行未换行，返回会话树及完整前缀字节数。
pub(super) fn decode(bytes: &[u8]) -> Result<(SessionTree, usize)> {
    let mut lines = bytes.split_inclusive(|b| *b == b'\n');
    let first = lines
        .find(|line| !line.iter().all(u8::is_ascii_whitespace))
        .context("会话文件为空")?;
    let header: SessionHeader = serde_json::from_slice(first).context("解析会话头失败")?;
    ensure!(header.record_type == "session", "非法会话头类型");
    let mut entries: Vec<SessionEntry> = Vec::new();
    let mut previous = HashMap::new();
    let mut end = bytes.len();
    for line in lines {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let done = line.ends_with(b"\n");
        let entry = match serde_json::from_slice::<SessionEntry>(line) {
            Ok(entry) if done || entry.batch.is_none() => entry,
            _ if !done => {
                end -= line.len();
                break;
            }
            Err(_) if header.version < 4 => continue,
            _ => anyhow::bail!("批次会话含不可识别的完整记录，拒绝跳过"),
        };
        if entry.batch.is_some() {
            ensure!(header.version == 4, "批次记录与会话版本不符");
            if let Some(&index) = previous.get(&entry.id) {
                ensure!(
                    serde_json::to_vec(&entries[index])? == serde_json::to_vec(&entry)?,
                    "重复的批次 ID 内容不同"
                );
                continue;
            }
            previous.insert(entry.id.clone(), entries.len());
        }
        entries.push(entry);
    }
    Ok((SessionTree::from_parts(header, entries), end))
}

/// 【会话存储】【处理尾部】检查 file 末行，保留完整的旧记录或截去未完成的尾行，返回修复结果。
fn repair(file: &mut File) -> Result<()> {
    let len = file.metadata()?.len();
    ensure!(len > 0, "会话文件缺少头部");
    file.seek(SeekFrom::End(-1))?;
    let mut byte = [0];
    file.read_exact(&mut byte)?;
    if byte[0] == b'\n' {
        return Ok(());
    }
    file.rewind()?;
    let mut bytes = vec![];
    file.read_to_end(&mut bytes)?;
    let (_, end) = decode(&bytes)?;
    if end < bytes.len() {
        file.set_len(end as u64)?;
    }
    if !bytes[..end].ends_with(b"\n") {
        file.write_all(b"\n")?;
    }
    Ok(())
}

/// 【会话存储】【串行写入】按 path 获取跨文件替换仍有效的写锁，返回持锁句柄，关闭时释放。
pub(super) fn lock_writer(path: &Path) -> Result<File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(name)?;
    lock.lock()?;
    Ok(lock)
}

/// 【会话存储】【记录复核】核对 disk 与 before 的完整数据，允许 JSON 浮点数往返带来的表示差异，返回一致性结果。
fn same_entries(disk: &[SessionEntry], before: &[SessionEntry]) -> Result<bool> {
    if disk.len() != before.len() {
        return Ok(false);
    }
    for (actual, expected) in disk.iter().zip(before) {
        if actual != expected
            && *actual != serde_json::from_slice::<SessionEntry>(&serde_json::to_vec(expected)?)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 【会话存储】【追加节点】锁定 path，对比 tree 快照，同步写入可选的 reply 和 entry，失败时返回错误。
pub(super) fn append(
    path: &Path,
    entry: &SessionEntry,
    tree: Option<&SessionTree>,
    reply: Option<&SessionEntry>,
) -> Result<()> {
    let _writer = lock_writer(path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("无法打开会话文件 {}", path.display()))?;
    repair(&mut file)?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    if let Some(before) = tree {
        // 1. 【会话存储】【分支复核】确认磁盘父链及本轮结果已落盘，重复写入相同批次不再追加
        file.rewind()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let (disk, _) = decode(&bytes)?;
        ensure!(disk.header.id == before.header.id, "会话 ID 已变化");
        if let Some(prev) = disk.entries.iter().find(|e| e.id == entry.id) {
            ensure!(
                serde_json::to_vec(prev)? == line[..line.len() - 1]
                    && reply.is_none_or(|r| disk.entries.get(before.entries.len()) == Some(r)),
                "批次 ID 冲突"
            );
            return Ok(());
        }
        ensure!(
            disk.leaf_id == before.leaf_id
                && match reply {
                    None => entry.parent_id == before.leaf_id,
                    Some(r) =>
                        r.parent_id == before.leaf_id && entry.parent_id.as_ref() == Some(&r.id),
                }
                && disk.header == before.header
                && same_entries(&disk.entries, &before.entries)?,
            "持久化分支或消息集合已变化"
        );
        // 2. 【会话存储】【原子替换】首次升级或同时提交答复和批次时整体替换，避免中断后只剩半个回合
        if reply.is_some() || entry.batch.is_some() && disk.header.version < 4 {
            let temp = path.with_extension(format!("{}.tmp", super::super::generate_entry_id()));
            let mut out = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp)?;
            let permissions = file.metadata()?.permissions();
            // Windows 不允许替换仍被打开的目标文件，先释放读取句柄再原子替换
            drop(file);
            let result = (|| -> Result<()> {
                out.set_permissions(permissions)?;
                if entry.batch.is_some() && disk.header.version < 4 {
                    let mut header = before.header.clone();
                    header.version = 4;
                    writeln!(out, "{}", serde_json::to_string(&header)?)?;
                    for old in &before.entries {
                        writeln!(out, "{}", serde_json::to_string(old)?)?;
                    }
                } else {
                    // 【会话存储】【前缀复用】无需升级时直接复用已校验的完整字节，避免重排历史或丢失扩展字段
                    out.write_all(&bytes)?;
                }
                if let Some(reply) = reply {
                    writeln!(out, "{}", serde_json::to_string(reply)?)?;
                }
                out.write_all(&line)?;
                out.sync_all()?;
                drop(out);
                std::fs::rename(&temp, path)?;
                Ok(())
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(&temp);
            }
            return result;
        }
    }
    // 3. 【会话存储】【发布前同步】失败回退至上一条完整记录，下次写入再次检查尾部
    // 写锁保证单写入者，显式定位到末尾避免依赖平台 O_APPEND 与截断句柄权限差异
    file.seek(SeekFrom::End(0))?;
    let start = file.metadata()?.len();
    if let Err(err) = file.write_all(&line).and_then(|_| {
        if tree.is_some() {
            file.sync_data()
        } else {
            file.flush()
        }
    }) {
        file.set_len(start)?;
        return Err(err.into());
    }
    Ok(())
}
