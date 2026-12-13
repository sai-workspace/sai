//! 【子会话】【实时控制】配置和审批始终绑定当前子会话。
use super::*;

impl UnifiedWorkerBridge {
    /// 【子会话】【设置选项】以 parent、worker、session 核对归属，返回是否投递合法的 key 和 value
    pub async fn set_worker_option(
        &self,
        parent: &str,
        worker: &str,
        session: &str,
        key: String,
        value: String,
    ) -> bool {
        let Some(detail) = self.detail_snapshots(Some(parent)).into_iter().find(|w| {
            w.summary.worker_id == worker && w.summary.session_id.as_deref() == Some(session)
        }) else {
            return false;
        };
        if !sai_core::worker::runtime::supports_option(&detail.config_options, &key, &value) {
            return false;
        }
        if worker.starts_with("wa-") {
            return self
                .hub
                .dispatch_command(
                    session,
                    ClientSessionCommand::SetConfigOption {
                        config_id: key,
                        value,
                    },
                )
                .is_ok();
        }
        self.runtime
            .set_worker_option(worker.into(), session.into(), key, value)
            .await
    }

    /// 【子会话】【接管审批】核对 worker 的实时请求 rpc，返回 option 是否已送达该会话
    pub(crate) fn answer_adopted(
        &self,
        worker: &str,
        rpc: &serde_json::Value,
        option: Option<String>,
    ) -> bool {
        let session = self
            .adopted
            .lock()
            .ok()
            .and_then(|map| map.get(worker).map(|a| a.session_id.clone()));
        let Some(session) = session else {
            return false;
        };
        let Some(snapshot) = self.hub.snapshot_live_session_transcript(&session) else {
            return false;
        };
        let Some(request_id) = snapshot.detail.pending_permission_id else {
            return false;
        };
        if !snapshot
            .pending_permission
            .is_some_and(|r| r.rpc_id == *rpc)
        {
            return false;
        }
        self.hub
            .dispatch_command(
                &session,
                ClientSessionCommand::AnswerPermission {
                    request_id,
                    option_id: option,
                },
            )
            .is_ok()
    }
}
