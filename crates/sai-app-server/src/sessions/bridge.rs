//! 【共享服务】【网页会话桥】网页命令与原生订阅在同一会话锁内完成核验，不使用第二套请求队列。
use super::*;
use sai_bots::hub::bridge::stable_request_id;
use serde_json::Value;

const HOST: &str = "app-server";
impl Live {
    /// 【共享服务】【发布会话】只发布初始化完成的实例，网页只持有回调弱引用，返回登记结果。
    pub(super) fn publish(self: &Arc<Self>) -> Result<()> {
        let state = locked(&self.state);
        let target = Arc::downgrade(self);
        self.hub.register_shared_session(
            &self.id,
            &self.backend,
            &self.cwd,
            state
                .history
                .iter()
                .chain(state.requests.values().map(|(_, event)| event))
                .map(Arc::as_ref),
            &state.ready,
            move |command| target.upgrade().context("共享会话已关闭")?.send(0, command),
        )
    }
    /// 【共享服务】【投影事件】向网页中枢发布 ev，不经客户端镜像，不重复执行命令。
    pub(super) fn mirror(&self, ev: &AcpEvent) {
        self.hub
            .ingest_host_event(HOST, HOST, &self.id, &self.backend, &self.cwd, ev);
    }
    /// 【共享服务】【审批撤销】按 id 和请求类型 form 移除所有入口的同一张卡片，不写入执行回执。
    pub(super) fn resolved(&self, state: &super::projection::State, id: Value, form: bool) {
        self.hub
            .mark_desktop_decision_resolved(&self.id, &stable_request_id(&id, ""), form);
        state.broadcast(
            Arc::new(AcpEvent::PermissionResolved {
                session_id: self.id.clone(),
                rpc_id: id,
            }),
            0,
        );
    }
    /// 【共享服务】【移除投影】释放当前会话的网页订阅状态，不影响其他会话。
    pub(super) fn unmirror(&self) {
        self.hub.unregister_host_session(HOST, &self.id);
    }
}
