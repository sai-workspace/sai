//! 【共享服务】【会话订阅】一条连接只持有订阅，关闭或更换后端不终止服务端会话。
use super::*;
use sai_core::acp::{AcpCommand, AcpEvent, BackendHandle, ResolvedAcpSpec};
use tokio::sync::mpsc;

impl Client {
    /// 【共享服务】【连接后端】传入后端规格、启动配置与事件发送端，返回异步命令句柄。
    pub fn backend(
        &self,
        spec: ResolvedAcpSpec,
        launch: &BuiltinLaunchConfig,
        events: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<BackendHandle> {
        let builtin = spec.is_builtin;
        let req = Request::Open {
            spec: Box::new(spec),
            launch: Box::new(launch.try_into()?),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let client = self.clone();
        tokio::spawn(async move {
            if let Err(err) = client.subscribe(req, rx, &events).await {
                let _ = events.send(AcpEvent::Disconnected(format!(
                    "共享服务连接中断，未重发操作，请重新连接并核对回执：{err}"
                )));
            }
        });
        Ok(BackendHandle::shared(tx, builtin))
    }
    /// 【共享服务】【双向转发】用 req 建立订阅，分别转发 rx 命令和 events 事件；任一方向关闭即释放连接。
    async fn subscribe(
        &self,
        req: Request,
        mut rx: mpsc::UnboundedReceiver<AcpCommand>,
        events: &mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<()> {
        let mut socket = self.connect().await?;
        wire::write(&mut socket, &req).await?;
        drop(req);
        let (mut reader, mut writer) = socket.split();
        let send = async {
            while let Some(cmd) = rx.recv().await {
                if matches!(cmd, AcpCommand::Shutdown) {
                    break;
                }
                wire::write(&mut writer, &cmd).await?;
            }
            Ok(())
        };
        let receive = async {
            loop {
                let ev = wire::read(&mut reader).await?;
                if events.send(ev).is_err() {
                    return Ok(());
                }
            }
        };
        tokio::select! {r=send=>r,r=receive=>r,_=events.closed()=>Ok(())}
    }
}
