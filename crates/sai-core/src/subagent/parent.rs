//! ACP 回放若缺少启动返回值，仅从当前父会话关联具有明确匹配信息的子会话（支持单回合多并行子代理）。

use std::collections::VecDeque;
use std::path::Path;

use super::{Agent, Cursor, Launch, child_ids, is_subagent_family_tool};

#[derive(Default)]
pub(super) struct ParentLog {
    cursor: Cursor,
    pending: VecDeque<(String, Launch)>,
    launches: Vec<(String, Launch, String)>,
    /// 父日志中是否观测到服务端重启终止子代理的系统通知
    pub saw_restart_stop: bool,
}

impl ParentLog {
    /// 【子代理】【关联父日志】在 `root` 增量读取 `parent` 新记录，为匹配的 `agents` 补齐会话标识。
    pub fn reconcile(&mut self, root: &Path, parent: &str, agents: &mut [Agent]) -> bool {
        self.reconcile_with_cap(root, parent, agents, 128 * 1024)
    }

    /// 【子代理】【带上限关联父日志】按 `max_bytes` 读取父日志并按 FIFO 顺序配对单回合并行启动的子代理。
    ///
    /// 参数:
    /// - `root`: 本地日志根目录
    /// - `parent`: 父会话标识
    /// - `agents`: 待补齐标识的子代理列表
    /// - `max_bytes`: 本次读取最大字节上限
    ///
    /// 返回:
    /// - 任一子代理标识或重启终止标志发生变更时返回 `true`
    pub fn reconcile_with_cap(
        &mut self,
        root: &Path,
        parent: &str,
        agents: &mut [Agent],
        max_bytes: u64,
    ) -> bool {
        for row in self.cursor.read_bounded(root, parent, max_bytes) {
            match row["type"].as_str() {
                Some("PLANNER_RESPONSE") => {
                    self.pending.clear();
                    if let Some(calls) = row["tool_calls"].as_array() {
                        for call in calls {
                            let name = call["name"].as_str().unwrap_or("");
                            if is_subagent_family_tool(name) {
                                self.saw_restart_stop = false;
                                self.pending
                                    .push_back((name.into(), Launch::from_args(&call["args"])));
                            }
                        }
                    }
                }
                Some("GENERIC") => {
                    let content = row["content"].as_str().unwrap_or("");
                    if content.contains("All your subagents and background tasks have been stopped")
                    {
                        self.saw_restart_stop = true;
                    }
                    if let Some((_, result)) = content.split_once("Created the following subagent:")
                        && let Some((name, launch)) = self.pending.pop_front()
                    {
                        for id in child_ids(result) {
                            if !self.launches.iter().any(|(_, _, seen)| seen == &id) {
                                self.launches.push((name.clone(), launch.clone(), id));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let mut changed = false;
        for index in 0..agents.len() {
            let agent = &agents[index];
            if agent.id.is_some() {
                continue;
            }
            let mut matches = self.launches.iter().filter(|(name, launch, id)| {
                name == &agent.tool
                    && launch.matches(&agent.launch)
                    && !agents.iter().any(|other| other.id.as_ref() == Some(id))
            });
            let Some((_, _, id)) = matches.next() else {
                continue;
            };
            if matches.next().is_none()
                && agents
                    .iter()
                    .filter(|other| {
                        other.id.is_none()
                            && other.tool == agent.tool
                            && other.launch.matches(&agent.launch)
                    })
                    .count()
                    == 1
            {
                agents[index].id = Some(id.clone());
                changed = true;
            }
        }
        changed
    }
}
