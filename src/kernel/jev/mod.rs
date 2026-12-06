//! 【内置内核】【Jev System One 引擎入口】提供基于 TypeSafe System One 的
//! 工具/技能/记忆按需暴露路由（Noul）与高置信结构化权限自动审核（Choice）。

pub mod audit;
pub mod client;
pub mod config;
pub mod routing;

pub use audit::{AuditFacts, AuditOutcome, review_permission_outcome};
pub use client::{HttpJevClient, JevEvaluator};
pub use config::{JevAuditConfig, JevConfig};
pub use routing::{
    Candidate, CandidateKind, DetailedSelection, Selection, SelectionLimits,
    build_routing_questions, build_routing_state, pending_candidates, select_candidates_detailed,
};
