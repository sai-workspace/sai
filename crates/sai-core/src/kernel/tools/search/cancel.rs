//! 【代码检索】【协作取消】将异步工具的生命周期传递给并行遍历和阻塞文件读取。

use std::io::{self, Read};
use std::path::Path;
use tokio::sync::{oneshot, watch};

pub(super) struct ScanCancel {
    cancel: watch::Receiver<bool>,
    owner: oneshot::Sender<()>,
}

impl ScanCancel {
    /// 【代码检索】【绑定取消】接收工具取消信号，返回扫描令牌和由异步调用持有的存活句柄。
    pub(super) fn new(cancel: watch::Receiver<bool>) -> (Self, oneshot::Receiver<()>) {
        let (owner, lifetime) = oneshot::channel();
        (Self { cancel, owner }, lifetime)
    }

    /// 【代码检索】【检查取消】工具被取消或异步等待者已经退出时返回真。
    pub(super) fn stopped(&self) -> bool {
        self.owner.is_closed() || *self.cancel.borrow()
    }

    /// 【代码检索】【检查取消】已停止时返回错误，防止上报不完整的结果。
    pub(super) fn check(&self) -> Result<(), String> {
        if self.stopped() {
            Err("检索已取消".into())
        } else {
            Ok(())
        }
    }

    /// 【代码检索】【文件读取】打开指定路径，返回每次读取前都会检查停止状态的文件流。
    pub(super) fn open(&self, path: &Path) -> io::Result<impl Read + '_> {
        Ok(ScanReader {
            file: std::fs::File::open(path)?,
            cancel: self,
        })
    }
}

struct ScanReader<'a> {
    file: std::fs::File,
    cancel: &'a ScanCancel,
}

impl Read for ScanReader<'_> {
    /// 【代码检索】【分块读取】将文件内容写入缓冲区，停止时返回零字节以结束搜索。
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.stopped() {
            Ok(0)
        } else {
            self.file.read(buf)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【代码检索】【取消回归】验证主动取消和释放等待者都能停止已有文件流。
    #[test]
    fn stopping_or_dropping_scan_interrupts_reads() {
        for cancel_explicitly in [true, false] {
            let (tx, rx) = watch::channel(false);
            let (scan, lifetime) = ScanCancel::new(rx);
            let mut reader = scan.open(Path::new("Cargo.toml")).unwrap();
            assert_eq!(reader.read(&mut [0; 1]).unwrap(), 1);
            if cancel_explicitly {
                tx.send(true).unwrap();
            } else {
                drop(lifetime);
            }
            assert_eq!(reader.read(&mut [0; 1]).unwrap(), 0);
            assert!(scan.check().is_err());
        }
    }
}
