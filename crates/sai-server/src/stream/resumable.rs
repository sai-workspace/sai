//! 【远程网关】【可续传流核心实现】维护每条逻辑流的出站帧环形缓冲（默认 3 分钟 / 4000 帧 / 4 MiB）、
//! `cseq` 命令去重表、附着/分离生命周期以及设备撤销时的强制终结机制。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::auth::mac::random_secret;
use crate::auth::now_ms;
use crate::protocol::PROTOCOL_VERSION;
use crate::protocol::stream::StreamAttachedFrame;

/// 逻辑流与物理套接字分离后的默认保留窗口（3 分钟）。
pub const RESUME_WINDOW_MS: i64 = 180_000;

/// 单条流最多缓存的未确认帧数上限。
pub const MAX_BUFFERED_FRAMES: usize = 4_000;

/// 单条流最多缓存的未确认字节数上限（4 MiB）。
pub const MAX_BUFFERED_BYTES: usize = 4 * 1024 * 1024;

/// 单个设备最多保留的分离态流数量。
pub const MAX_DETACHED_PER_DEVICE: usize = 16;

/// 全局可续传流总数上限。
pub const MAX_TOTAL_STREAMS: usize = 256;

/// 同一条流被新物理套接字接管时旧套接字收到的关闭码。
pub const STREAM_SUPERSEDED_CLOSE_CODE: u16 = 4000;

/// 服务端无法续传（过期、缓冲缺口或服务端重启 epoch 变化）时的关闭码。
pub const STREAM_NOT_RESUMABLE_CLOSE_CODE: u16 = 4001;

/// 客户端在 WS URL 查询参数中提交的续传握手参数。
#[derive(Debug, Clone)]
pub struct ResumeParams {
    /// 22 位 Base64URL 流标识
    pub stream_id: String,
    /// 客户端已确认消费的最大出站帧号
    pub ack: u64,
    /// 可选的服务端代际标识（首次新建流时不传，续传时必传）
    pub epoch: Option<String>,
}

impl ResumeParams {
    /// 校验流标识与参数格式是否合法。
    ///
    /// 参数:
    /// - `stream_id`: 查询参数 `stream`
    /// - `ack`: 查询参数 `ack`（缺省为 `0`）
    /// - `epoch`: 查询参数 `epoch`
    ///
    /// 返回:
    /// - 格式合法时返回 `Some(ResumeParams)`
    pub fn parse(stream_id: Option<&str>, ack: Option<u64>, epoch: Option<&str>) -> Option<Self> {
        let sid = stream_id?.trim();
        if sid.len() != 22
            || !sid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        let parsed_epoch = match epoch {
            Some(ep) => {
                let t = ep.trim();
                if t.is_empty()
                    || t.len() > 64
                    || !t
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return None;
                }
                Some(t.to_owned())
            }
            None => None,
        };
        Some(Self {
            stream_id: sid.to_owned(),
            ack: ack.unwrap_or(0),
            epoch: parsed_epoch,
        })
    }
}

/// 单条已编号出站文本帧。
#[derive(Debug, Clone)]
struct BufferedFrame {
    seq: u64,
    text: String,
}

/// 内存中的单条逻辑流状态。
struct LogicalStream {
    key: String,
    device_id: String,
    attached_conn_id: Option<u64>,
    detached_at_ms: Option<i64>,
    seq: u64,
    cack: u64,
    frames: VecDeque<BufferedFrame>,
    buffered_bytes: usize,
    overflowed_while_detached: bool,
}

/// 物理 WS 尝试附着逻辑流后的决策结果。
#[derive(Debug, Clone)]
pub enum AttachDecision {
    /// 成功建立新流或续传既有流，携带控制帧与需立即补发的帧列表
    Attached {
        stream_key: String,
        conn_id: u64,
        attached_frame: StreamAttachedFrame,
        replay_frames: Vec<String>,
        is_resumed: bool,
    },
    /// 无法续传，应发送 `stream_attached(resumed=false)` 后立即以 `4001` 关闭物理套接字
    Rejected { attached_frame: StreamAttachedFrame },
}

/// 客户端命令序号查重结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandDedup {
    /// 首次收到，应执行该命令
    Execute,
    /// 已执行过的重发命令，直接回发 `command_ack` 跳过执行
    Duplicate,
    /// 流不存在或已结束
    MissingStream,
}

struct ManagerInner {
    next_conn_id: u64,
    streams: HashMap<String, LogicalStream>,
}

/// 线程安全的可续传逻辑流管理器。
pub struct ResumableStreamManager {
    epoch: String,
    window_ms: i64,
    max_frames: usize,
    max_bytes: usize,
    inner: Mutex<ManagerInner>,
}

impl Default for ResumableStreamManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ResumableStreamManager {
    /// 创建带随机 `epoch` 的默认配置流管理器。
    pub fn new() -> Self {
        Self::with_limits(
            random_secret(16),
            RESUME_WINDOW_MS,
            MAX_BUFFERED_FRAMES,
            MAX_BUFFERED_BYTES,
        )
    }

    /// 使用显式参数创建流管理器（便于单元测试覆盖溢出与过期边界）。
    ///
    /// 参数:
    /// - `epoch`: 服务端运行代际标识
    /// - `window_ms`: 分离后保留毫秒数
    /// - `max_frames`: 单流最大缓冲帧数
    /// - `max_bytes`: 单流最大缓冲字节数
    ///
    /// 返回:
    /// - 初始化后的 `ResumableStreamManager`
    pub fn with_limits(epoch: String, window_ms: i64, max_frames: usize, max_bytes: usize) -> Self {
        Self {
            epoch,
            window_ms,
            max_frames: max_frames.max(2),
            max_bytes: max_bytes.max(256),
            inner: Mutex::new(ManagerInner {
                next_conn_id: 1,
                streams: HashMap::new(),
            }),
        }
    }

    /// 返回当前服务端流代际 `epoch`。
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// 尝试将一条新建立的物理 WebSocket 附着到逻辑流上（支持全新建立与断线续传）。
    ///
    /// 参数:
    /// - `device_id`: 已认证设备 ID
    /// - `session_id`: 目标会话 ID
    /// - `params`: 解析后的续传参数
    ///
    /// 返回:
    /// - `AttachDecision::Attached` 或 `AttachDecision::Rejected`
    pub fn attach(
        &self,
        device_id: &str,
        session_id: &str,
        params: &ResumeParams,
    ) -> AttachDecision {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        self.prune_expired_locked(&mut guard, now);

        let key = format!("{device_id}|{session_id}|{}", params.stream_id);

        // 1. 若客户端未携带 epoch，视为新建流（同名旧流被替换）
        let Some(req_epoch) = params.epoch.as_deref() else {
            guard.streams.remove(&key);
            self.enforce_global_limit_locked(&mut guard);
            let conn_id = alloc_conn_id(&mut guard);
            guard.streams.insert(
                key.clone(),
                LogicalStream {
                    key: key.clone(),
                    device_id: device_id.to_owned(),
                    attached_conn_id: Some(conn_id),
                    detached_at_ms: None,
                    seq: 0,
                    cack: 0,
                    frames: VecDeque::new(),
                    buffered_bytes: 0,
                    overflowed_while_detached: false,
                },
            );
            return AttachDecision::Attached {
                stream_key: key,
                conn_id,
                attached_frame: StreamAttachedFrame {
                    frame_type: "stream_attached".to_owned(),
                    v: PROTOCOL_VERSION,
                    stream: params.stream_id.clone(),
                    epoch: self.epoch.clone(),
                    resumed: false,
                    reason: Some("new".to_owned()),
                    cack: 0,
                    next: 1,
                    last: 0,
                },
                replay_frames: Vec::new(),
                is_resumed: false,
            };
        };

        // 2. 携带 epoch 时校验服务端代际、流存活状态与帧缓冲连续性
        if req_epoch != self.epoch {
            guard.streams.remove(&key);
            return AttachDecision::Rejected {
                attached_frame: self.reject_frame(&params.stream_id, "epoch"),
            };
        }

        let Some(existing) = guard.streams.get_mut(&key) else {
            return AttachDecision::Rejected {
                attached_frame: self.reject_frame(&params.stream_id, "expired"),
            };
        };

        let has_gap = existing.overflowed_while_detached
            || params.ack > existing.seq
            || match existing.frames.front() {
                Some(first) => params.ack + 1 < first.seq,
                None => params.ack < existing.seq,
            };
        if has_gap {
            guard.streams.remove(&key);
            return AttachDecision::Rejected {
                attached_frame: self.reject_frame(&params.stream_id, "gap"),
            };
        }

        // 3. 续传成功：先按 ack 裁剪旧缓冲，再收集待补发帧并切换活跃物理连接编号
        trim_frames(existing, params.ack);
        let replay_frames: Vec<String> = existing
            .frames
            .iter()
            .filter(|f| f.seq > params.ack)
            .map(|f| f.text.clone())
            .collect();
        let next_seq = params.ack + 1;
        let last_seq = existing.seq;
        let cack = existing.cack;
        let conn_id = guard.next_conn_id;
        guard.next_conn_id = guard.next_conn_id.saturating_add(1);
        if let Some(stream) = guard.streams.get_mut(&key) {
            stream.attached_conn_id = Some(conn_id);
            stream.detached_at_ms = None;
        }

        AttachDecision::Attached {
            stream_key: key,
            conn_id,
            attached_frame: StreamAttachedFrame {
                frame_type: "stream_attached".to_owned(),
                v: PROTOCOL_VERSION,
                stream: params.stream_id.clone(),
                epoch: self.epoch.clone(),
                resumed: true,
                reason: None,
                cack,
                next: next_seq,
                last: last_seq,
            },
            replay_frames,
            is_resumed: true,
        }
    }

    /// 为一条出站 JSON 对象帧分配递增 `seq` 并写入环形缓冲；若当前连接已不是该流最新物理连接返回 `None`。
    ///
    /// 参数:
    /// - `stream_key`: 逻辑流键
    /// - `conn_id`: 当前物理连接编号
    /// - `raw_json`: 原始 JSON 对象字符串（以 `{` 开头）
    ///
    /// 返回:
    /// - 注入 `"seq":N` 后的完整出站帧文本
    pub fn record_outbound(
        &self,
        stream_key: &str,
        conn_id: u64,
        raw_json: &str,
    ) -> Option<String> {
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        let stream = guard.streams.get_mut(stream_key)?;
        if stream.attached_conn_id != Some(conn_id) {
            return None;
        }
        stream.seq = stream.seq.saturating_add(1);
        let numbered = inject_seq(stream.seq, raw_json);
        stream.buffered_bytes = stream.buffered_bytes.saturating_add(numbered.len());
        stream.frames.push_back(BufferedFrame {
            seq: stream.seq,
            text: numbered.clone(),
        });
        while stream.frames.len() > 1
            && (stream.frames.len() > self.max_frames || stream.buffered_bytes > self.max_bytes)
        {
            if let Some(evicted) = stream.frames.pop_front() {
                stream.buffered_bytes = stream.buffered_bytes.saturating_sub(evicted.text.len());
            }
            if stream.attached_conn_id.is_none() {
                stream.overflowed_while_detached = true;
            }
        }
        Some(numbered)
    }

    /// 检查给定物理连接是否仍为目标逻辑流的当前活跃连接（被新连接接管后返回 `false`）。
    pub fn is_current_connection(&self, stream_key: &str, conn_id: u64) -> bool {
        let guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        guard
            .streams
            .get(stream_key)
            .is_some_and(|s| s.attached_conn_id == Some(conn_id))
    }

    /// 根据客户端上报的 `ack` 裁剪已确认缓冲，释放内存。
    pub fn acknowledge_frames(&self, stream_key: &str, ack: u64) {
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        if let Some(stream) = guard.streams.get_mut(stream_key) {
            trim_frames(stream, ack);
        }
    }

    /// 校验客户端上行命令序号 `cseq`，实现断线重发幂等去重。
    ///
    /// 参数:
    /// - `stream_key`: 逻辑流键
    /// - `cseq`: 客户端命令序号
    ///
    /// 返回:
    /// - 首次执行返回 `Execute`，已执行过返回 `Duplicate`
    pub fn check_and_mark_command(&self, stream_key: &str, cseq: u64) -> CommandDedup {
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        let Some(stream) = guard.streams.get_mut(stream_key) else {
            return CommandDedup::MissingStream;
        };
        if cseq <= stream.cack {
            return CommandDedup::Duplicate;
        }
        stream.cack = cseq;
        CommandDedup::Execute
    }

    /// 物理套接字断开时将逻辑流转为分离态（保留缓冲等待 3 分钟内续传）。
    /// 若该连接已被新连接接管，则忽略本次旧连接关闭事件。
    pub fn detach(&self, stream_key: &str, conn_id: u64) {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        let Some(stream) = guard.streams.get_mut(stream_key) else {
            return;
        };
        if stream.attached_conn_id != Some(conn_id) {
            return;
        }
        let device_id = stream.device_id.clone();
        stream.attached_conn_id = None;
        stream.detached_at_ms = Some(now);
        self.enforce_detached_per_device_locked(&mut guard, &device_id);
    }

    /// 立即销毁指定设备名下的全部逻辑流（设备被撤销或过期时调用）。
    pub fn terminate_device(&self, device_id: &str) {
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        guard.streams.retain(|_, s| s.device_id != device_id);
    }

    /// 清理超过分离窗口未重连的逻辑流。
    pub fn prune_expired(&self) {
        let now = now_ms();
        let mut guard = self.inner.lock().expect("ResumableStreamManager 锁中毒");
        self.prune_expired_locked(&mut guard, now);
    }

    fn reject_frame(&self, stream_id: &str, reason: &str) -> StreamAttachedFrame {
        StreamAttachedFrame {
            frame_type: "stream_attached".to_owned(),
            v: PROTOCOL_VERSION,
            stream: stream_id.to_owned(),
            epoch: self.epoch.clone(),
            resumed: false,
            reason: Some(reason.to_owned()),
            cack: 0,
            next: 1,
            last: 0,
        }
    }

    fn prune_expired_locked(&self, guard: &mut ManagerInner, now: i64) {
        guard.streams.retain(|_, s| match s.detached_at_ms {
            Some(at) => now - at < self.window_ms,
            None => true,
        });
    }

    fn enforce_detached_per_device_locked(&self, guard: &mut ManagerInner, device_id: &str) {
        let mut detached: Vec<(String, i64)> = guard
            .streams
            .values()
            .filter(|s| s.device_id == device_id && s.attached_conn_id.is_none())
            .map(|s| (s.key.clone(), s.detached_at_ms.unwrap_or(0)))
            .collect();
        if detached.len() <= MAX_DETACHED_PER_DEVICE {
            return;
        }
        detached.sort_by_key(|(_, ts)| *ts);
        let remove_count = detached.len() - MAX_DETACHED_PER_DEVICE;
        for (key, _) in detached.into_iter().take(remove_count) {
            guard.streams.remove(&key);
        }
    }

    fn enforce_global_limit_locked(&self, guard: &mut ManagerInner) {
        while guard.streams.len() >= MAX_TOTAL_STREAMS {
            let victim = guard
                .streams
                .values()
                .min_by_key(|s| (s.attached_conn_id.is_some(), s.detached_at_ms.unwrap_or(0)))
                .map(|s| s.key.clone());
            if let Some(key) = victim {
                guard.streams.remove(&key);
            } else {
                break;
            }
        }
    }
}

fn alloc_conn_id(guard: &mut ManagerInner) -> u64 {
    let id = guard.next_conn_id;
    guard.next_conn_id = guard.next_conn_id.saturating_add(1);
    id
}

fn trim_frames(stream: &mut LogicalStream, ack: u64) {
    while let Some(front) = stream.frames.front() {
        if front.seq <= ack {
            if let Some(evicted) = stream.frames.pop_front() {
                stream.buffered_bytes = stream.buffered_bytes.saturating_sub(evicted.text.len());
            }
        } else {
            break;
        }
    }
}

/// 将 `"seq":N` 注入到出站 JSON 对象首字段，保持零二次反序列化开销。
fn inject_seq(seq: u64, raw_json: &str) -> String {
    let trimmed = raw_json.trim();
    if trimmed == "{}" {
        format!("{{\"seq\":{seq}}}")
    } else if let Some(rest) = trimmed.strip_prefix('{') {
        format!("{{\"seq\":{seq},{rest}")
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumes_missed_frames_and_deduplicates_cseq_after_reconnect() {
        let mgr = ResumableStreamManager::with_limits("ep1".into(), 60_000, 100, 1024 * 1024);
        let sid = "AAAAAAAAAAAAAAAAAAAAAA";

        // 1. 新建逻辑流并发送 3 帧
        let first = mgr.attach(
            "dev1",
            "sess1",
            &ResumeParams::parse(Some(sid), None, None).unwrap(),
        );
        let (key, c1) = match first {
            AttachDecision::Attached {
                stream_key,
                conn_id,
                is_resumed,
                ..
            } => {
                assert!(!is_resumed);
                (stream_key, conn_id)
            }
            _ => panic!("首次附着应成功"),
        };
        assert_eq!(
            mgr.record_outbound(&key, c1, r#"{"type":"agent_message_chunk","text":"A"}"#),
            Some(r#"{"seq":1,"type":"agent_message_chunk","text":"A"}"#.into())
        );
        assert!(
            mgr.record_outbound(&key, c1, r#"{"type":"agent_message_chunk","text":"B"}"#)
                .is_some()
        );
        assert!(
            mgr.record_outbound(&key, c1, r#"{"type":"agent_message_chunk","text":"C"}"#)
                .is_some()
        );
        assert_eq!(mgr.check_and_mark_command(&key, 1), CommandDedup::Execute);
        assert_eq!(mgr.check_and_mark_command(&key, 1), CommandDedup::Duplicate);

        // 2. 物理断连后带着 ack=1、epoch="ep1" 续传，仅补发 seq 2 和 3
        mgr.detach(&key, c1);
        let resumed = mgr.attach(
            "dev1",
            "sess1",
            &ResumeParams::parse(Some(sid), Some(1), Some("ep1")).unwrap(),
        );
        match resumed {
            AttachDecision::Attached {
                attached_frame,
                replay_frames,
                is_resumed,
                ..
            } => {
                assert!(is_resumed);
                assert_eq!(attached_frame.cack, 1);
                assert_eq!(attached_frame.next, 2);
                assert_eq!(attached_frame.last, 3);
                assert_eq!(replay_frames.len(), 2);
                assert!(replay_frames[0].contains(r#""seq":2"#));
                assert!(replay_frames[1].contains(r#""seq":3"#));
            }
            _ => panic!("合法续传应成功"),
        }

        // 3. 错误 epoch 必须返回 Rejected(reason="epoch")
        let rejected = mgr.attach(
            "dev1",
            "sess1",
            &ResumeParams::parse(Some(sid), Some(2), Some("wrong_ep")).unwrap(),
        );
        match rejected {
            AttachDecision::Rejected { attached_frame } => {
                assert!(!attached_frame.resumed);
                assert_eq!(attached_frame.reason.as_deref(), Some("epoch"));
            }
            _ => panic!("错误 epoch 必须拒绝续传"),
        }
    }
}
