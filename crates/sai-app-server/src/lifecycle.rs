//! 【共享服务】【生命周期】只监听回环接口，进程独占锁覆盖初始化到任务结算的整个阶段。
use super::{control::Service, schedules::Schedules, sessions::Registry};
use anyhow::{Context, Result, ensure};
use sai_protocol::{
    profile::{Endpoint, lock_file},
    wire,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, Semaphore},
    task::JoinSet,
    time::timeout,
};

/// 【共享服务】【启动服务】使用首次启动目录 cwd 运行本机服务，直到用户明确停止；返回关闭结果。
pub async fn serve(cwd: PathBuf) -> Result<()> {
    // 1. 【共享服务】【单实例】独立于客户端的管理锁，手工前台启动也不能重复持有内核
    let lock = lock_file("instance.lock")?;
    lock.try_lock().context("当前档案已有共享服务")?;
    let cwd = sai_core::paths::canonicalize_clean(&cwd)?;
    ensure!(cwd.is_dir(), "工作目录不存在");
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = Endpoint::new(listener.local_addr()?.port());
    let bots = sai_bots::BotService::start(cwd).await?;
    let service = Arc::new(Service {
        registry: Registry::new(bots.hub()),
        schedules: Schedules::default(),
        bots,
        stop: Notify::new(),
    });
    let published = endpoint.publish()?;
    let mut connections = JoinSet::new();
    let slots = Arc::new(Semaphore::new(128));
    let mut maintenance = tokio::time::interval(Duration::from_secs(60));
    let signal = shutdown_signal();
    tokio::pin!(signal);
    // 2. 【共享服务】【连接管理】断开只释放对应订阅，不触发取消、计划停止或任务重放
    let result = loop {
        tokio::select! {
            _=service.stop.notified()=>break Ok(()),
            _=maintenance.tick()=>service.registry.reap().await,
            result=&mut signal=>break result,
            Some(_)=connections.join_next(),if !connections.is_empty()=>{},
            incoming=listener.accept()=>{
                let (stream,addr)=match incoming {Ok(pair)=>pair, Err(e)=>break Err(e.into())};
                if !addr.ip().is_loopback(){continue;}
                let Ok(slot)=slots.clone().try_acquire_owned() else {continue};
                let service=service.clone();
                let key=endpoint.key;
                connections.spawn(async move {
                    let _permit=slot;
                    let _=connection(stream,service,key).await;
                });
            }
        }
    };
    // 3. 【共享服务】【安全停机】拒绝新连接，关闭订阅，已认领的计划仍需结算真实执行结果
    drop(listener);
    drop(published);
    connections.shutdown().await;
    let service = Arc::try_unwrap(service).map_err(|_| anyhow::anyhow!("连接尚未释放"))?;
    service.registry.shutdown().await;
    service.bots.shutdown().await;
    service.schedules.shutdown().await;
    result
}

/// 【共享服务】【认证接入】用 key 校验新连接 stream，超时即拒绝接入；已认证的请求交给 service。
async fn connection(mut stream: TcpStream, service: Arc<Service>, key: [u8; 32]) -> Result<()> {
    stream.set_nodelay(true)?;
    timeout(
        Duration::from_secs(3),
        wire::authenticate(&mut stream, &key, true),
    )
    .await??;
    let req = timeout(Duration::from_secs(15), wire::read(&mut stream)).await??;
    service.handle(stream, req).await
}

/// 【共享服务】【系统退出】无参数，收到中断或终止信号后返回，不依据客户端数量决定服务寿命。
async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {r=tokio::signal::ctrl_c()=>r?,_=term.recv()=>{}}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}
