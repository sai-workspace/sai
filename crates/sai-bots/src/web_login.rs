//! 【本机登录】【一次性登录码】维护浏览器本机登录使用的一次性随机码，短时有效且消费即失效。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::auth::mac::random_secret;

/// 一次性登录码有效期。
const CODE_TTL: Duration = Duration::from_secs(5 * 60);

/// 一次性登录码管理器。
#[derive(Default)]
pub struct WebLoginManager {
    codes: Mutex<HashMap<String, Instant>>,
}

impl WebLoginManager {
    /// 创建空的一次性登录码管理器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 签发一个短时有效的一次性登录码。
    ///
    /// 返回:
    /// - 随机一次性登录码
    pub fn issue(&self) -> String {
        let now = Instant::now();
        let code = random_secret(24);
        let mut guard = self.codes.lock().expect("登录码锁中毒");
        guard.retain(|_, expires_at| *expires_at > now);
        guard.insert(code.clone(), now + CODE_TTL);
        code
    }

    /// 消费并校验一次性登录码，合法码立即失效。
    ///
    /// 参数:
    /// - `code`: 浏览器提交的一次性登录码
    ///
    /// 返回:
    /// - 校验通过返回 true
    pub fn consume(&self, code: &str) -> bool {
        let now = Instant::now();
        let mut guard = self.codes.lock().expect("登录码锁中毒");
        guard.retain(|_, expires_at| *expires_at > now);
        guard
            .remove(code.trim())
            .is_some_and(|expires_at| expires_at > now)
    }

    /// 【本机登录】【测试计数】返回当前已签发且未过期的登录码数量，供隔离测试确认未误签发。
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        let now = Instant::now();
        self.codes
            .lock()
            .expect("登录码锁中毒")
            .values()
            .filter(|expires_at| **expires_at > now)
            .count()
    }
}
