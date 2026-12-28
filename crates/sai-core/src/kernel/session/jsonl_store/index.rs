//! 【会话存储】【摘要索引】同一仓库的所有副本共享进程内索引，不写入用户会话目录。

use super::{SessionSummary, summary};
use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_ENTRIES: usize = 4096;
const MAX_ENTRY_BYTES: usize = 4096;

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Stamp {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    /// 【会话存储】【检查版本】从 meta 获取文件版本，无法获取修改时间时跳过缓存。
    pub(super) fn new(meta: &Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            modified: meta.modified().ok()?,
            len: meta.len(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct SummaryIndex {
    entries: HashMap<PathBuf, (Stamp, Option<SessionSummary>)>,
    #[cfg(test)]
    pub(super) scans: usize,
}

impl SummaryIndex {
    /// 【会话存储】【登记摘要】从已加载的 tree 提取 path 在 stamp 版本的列表信息，不持有正文。
    pub(super) fn remember(&mut self, path: &Path, stamp: Stamp, tree: &super::SessionTree) {
        let item = tree.has_substantive_content().then(|| SessionSummary {
            title: tree.derived_title(),
            session_id: tree.header.id.clone(),
            cwd: tree.header.cwd.clone(),
            updated_at: chrono::DateTime::<chrono::Utc>::from(stamp.modified).to_rfc3339(),
            backend: "builtin".into(),
            parent_session_id: tree.header.parent_session.clone(),
        });
        self.entries.remove(path);
        if self.accepts(&item) {
            self.entries.insert(path.to_path_buf(), (stamp, item));
        }
    }

    /// 【会话存储】【限制索引】核对条目数量和 item 总文本长度，返回是否允许缓存。
    fn accepts(&self, item: &Option<SessionSummary>) -> bool {
        self.entries.len() < MAX_ENTRIES
            && item.as_ref().is_none_or(|s| {
                s.title.len()
                    + s.cwd.len()
                    + s.session_id.len()
                    + s.parent_session_id.as_ref().map_or(0, String::len)
                    <= MAX_ENTRY_BYTES
            })
    }
    /// 【会话存储】【查询列表】按 files 的时间顺序返回 cwd 下有效会话，完整扫描时清理已删除的路径。
    pub(super) fn list(
        &mut self,
        files: Vec<(chrono::DateTime<chrono::Utc>, PathBuf)>,
        cwd: Option<&str>,
    ) -> Vec<SessionSummary> {
        let cwd = cwd.filter(|s| !s.trim().is_empty());
        if cwd.is_none() {
            let paths: std::collections::HashSet<_> = files.iter().map(|(_, p)| p).collect();
            self.entries.retain(|path, _| paths.contains(path));
        }
        files
            .into_iter()
            .filter_map(|(modified, path)| self.get(&path, modified))
            .filter(|item| cwd.is_none_or(|s| item.cwd == s))
            .collect()
    }

    /// 【会话存储】【刷新单项】根据 path 与 modified 查询摘要，只缓存扫描期间版本未变化的文件。
    fn get(
        &mut self,
        path: &Path,
        modified: chrono::DateTime<chrono::Utc>,
    ) -> Option<SessionSummary> {
        let stamp = Stamp::new(&fs::metadata(path).ok()?);
        if let Some((previous, item)) = self.entries.get(path)
            && Some(previous) == stamp.as_ref()
        {
            return item.clone();
        }
        self.entries.remove(path);
        #[cfg(test)]
        {
            self.scans += 1;
        }
        let file = File::open(path).ok()?;
        let item = summary::read(BufReader::new(&file), modified.to_rfc3339()).ok()?;
        if self.accepts(&item)
            && let Some(stamp) = stamp
            && chrono::DateTime::<chrono::Utc>::from(stamp.modified) == modified
            && file.metadata().ok().and_then(|m| Stamp::new(&m)).as_ref() == Some(&stamp)
        {
            self.entries.insert(path.to_owned(), (stamp, item.clone()));
        }
        item
    }
}
