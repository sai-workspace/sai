//! 【会话存储】【启动恢复】一次性移交已校验的会话树，避免在命令行、内核和历史列表之间重复解码。

use super::{JsonlSessionStore, SessionHeader, SessionTree, index::Stamp, journal};
use crate::kernel::session::SessionModelSelection;
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct ResumeSnapshot {
    path: PathBuf,
    stamp: Option<Stamp>,
    tree: SessionTree,
}

/// 启动配置可被多个宿主克隆，但完整会话树只允许转移一次。
#[derive(Clone)]
pub struct ResumeSeed(Arc<Mutex<Option<ResumeSnapshot>>>);

impl ResumeSnapshot {
    /// 【会话存储】【复核记录】从 path 解码并校验完整 id，返回包含稳定文件版本的快照。
    pub(super) fn read(path: PathBuf, id: &str) -> Result<Self> {
        let file =
            File::open(&path).with_context(|| format!("读取会话文件失败 {}", path.display()))?;
        let version = || file.metadata().ok().and_then(|meta| Stamp::new(&meta));
        let before = version();
        let (tree, _) = journal::decode(BufReader::new(&file))?;
        ensure!(tree.header.id == id, "会话文件已变化，请重新选择会话");
        let stamp = before.filter(|s| Some(s) == version().as_ref());
        Ok(Self { path, stamp, tree })
    }

    /// 【会话存储】【排除草稿】返回当前会话是否含有有效记录。
    pub(super) fn has_content(&self) -> bool {
        self.tree.has_substantive_content()
    }

    /// 【会话存储】【读取头部】返回启动时用于确定工作目录和完整会话标识的文件头。
    pub fn header(&self) -> &SessionHeader {
        &self.tree.header
    }

    /// 【会话存储】【读取偏好】返回当前分支上一次选择的模型和思考等级。
    pub fn model_selection(&self) -> SessionModelSelection {
        self.tree.model_selection()
    }

    /// 【会话存储】【移交快照】将当前快照转换为可随启动配置传递的一次性句柄。
    pub fn into_seed(self) -> ResumeSeed {
        ResumeSeed(Arc::new(Mutex::new(Some(self))))
    }

    /// 【会话存储】【复用摘要】向 store 登记稳定版本的摘要，返回文件路径和会话树。
    pub(super) fn unpack(self, store: &JsonlSessionStore) -> (PathBuf, SessionTree) {
        if let Some(stamp) = self.stamp {
            store
                .index
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remember(&self.path, stamp, &self.tree);
        }
        (self.path, self.tree)
    }
}

impl JsonlSessionStore {
    /// 【会话存储】【确认版本】核对 seed、id、仓库根目录与文件版本，失效时按 cwd 重新定位并读取。
    pub(crate) fn load_startup(
        &self,
        id: &str,
        cwd: &str,
        seed: Option<ResumeSeed>,
    ) -> Result<(PathBuf, SessionTree)> {
        let snapshot = seed.and_then(|s| s.0.lock().unwrap_or_else(|e| e.into_inner()).take());
        if let Some(snapshot) = snapshot
            && snapshot.header().id == id
            && snapshot.path.parent().and_then(|p| p.parent()) == Some(self.root.as_path())
            && let Some(stamp) = &snapshot.stamp
            && snapshot
                .path
                .metadata()
                .ok()
                .and_then(|m| Stamp::new(&m))
                .as_ref()
                == Some(stamp)
        {
            return Ok(snapshot.unpack(self));
        }
        self.load(id, Some(cwd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::session::SessionEntryKind;

    /// 【会话存储】【校验移交】确认只消费一次、列表复用摘要，追加内容后必须重新加载。
    #[test]
    fn startup_reuses_only_an_unchanged_snapshot() {
        let dir = std::env::temp_dir().join(format!("sai-resume-{:x}", rand::random::<u64>()));
        let store = JsonlSessionStore::new(dir.clone());
        let mut tree = SessionTree::new("/work".into(), None);
        tree.append(SessionEntryKind::SessionInfo {
            title: "first".into(),
            source: None,
        });
        let path = store.create(&tree).unwrap();
        let id = &tree.header.id.clone();
        let snapshot = store.snapshot_if_found(id, None).unwrap().unwrap();
        let pointer = snapshot.tree.entries.as_ptr();
        let seed = snapshot.into_seed();
        let (_, loaded) = store.load_startup(id, "/work", Some(seed.clone())).unwrap();
        assert_eq!(pointer, loaded.entries.as_ptr());
        assert!(seed.0.lock().unwrap().is_none());
        assert_eq!(store.list(None)[0].title, "first");
        assert_eq!(store.index.lock().unwrap().scans, 0);
        let stale = store.latest_main_snapshot("/work").unwrap().into_seed();
        let entry = tree.append(SessionEntryKind::SessionInfo {
            title: "second".into(),
            source: None,
        });
        store.append(&path, &entry).unwrap();
        let (_, reloaded) = store.load_startup(id, "/work", Some(stale)).unwrap();
        assert_eq!(reloaded.derived_title(), "second");
        assert_eq!(store.list(None)[0].title, "second");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
