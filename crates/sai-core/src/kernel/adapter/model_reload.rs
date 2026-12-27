//! 【模型请求】【原地刷新】区分刷新已有配置和显式切换模型，避免单独保存请求设置改变会话路由。

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::adapter_prompt_inspect::apply_session_model_switch;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::loop_runner::LoopRuntime;

/// 【模型请求】【重新加载】使用 runtime 更新 session_id 对应的 session，target 为空时保留原模型。
/// 返回是否需要发送显式切换的全局确认事件，普通保存只向对应会话更新配置。
pub(super) fn reload(
    runtime: &LoopRuntime,
    session_id: &str,
    session: &mut BuiltinSession,
    target: &str,
) -> bool {
    // 1. 【模型请求】【校验配置】加载失败时保留运行中的模型和凭据
    if let Err(error) = runtime.config.reload_from_disk(false) {
        let _ = runtime
            .event_tx
            .send(AcpEvent::Error(format!("重载模型配置失败：{error}")));
        return false;
    }
    let activate = !target.trim().is_empty();
    let current = session.model.full_key();
    let model = runtime.config.with_registry(|registry| {
        if activate {
            registry.find_or_derive(target)
        } else {
            registry.find(&current).cloned()
        }
        .unwrap_or_else(|| registry.default_model())
    });

    // 2. 【模型请求】【保持会话】同一模型直接更新规格，无需改写默认路由或新增模型切换记录
    if !activate && model.full_key().eq_ignore_ascii_case(&current) {
        session.thinking = model.clamp_thinking(session.thinking);
        session.model = model;
    } else {
        apply_session_model_switch(
            runtime,
            &runtime.store,
            &runtime.event_tx,
            session_id,
            session,
            model,
            activate,
        );
    }
    if !activate {
        let options = runtime.config.with_registry(|registry| {
            registry.build_config_options(&session.model, session.thinking, session.mode.as_str())
        });
        let _ = runtime.event_tx.send(AcpEvent::Update {
            session_id: session_id.to_owned(),
            update: SessionUpdate::ConfigOptions(options),
        });
    }
    activate
}
