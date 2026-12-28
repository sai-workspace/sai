//! 【内置内核】【Keenable 供应商单元测试】覆盖查询过滤参数拼装、扩展配置解析与错误分类。

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;
use crate::kernel::tools::web::KEENABLE_PROVIDER_ID;

    #[test]
    fn composes_keenable_filters_and_normalizes_domains() {
        let req = WebSearchRequest {
            query: "rust async".into(),
            count: 5,
            ori_question: None,
            localization: None,
            need_content: false,
            include_domains: vec!["https://docs.rs/".into()],
            exclude_domains: vec!["https://spam.example/path".into()],
            languages: vec![],
            after: Some("2025-01-01".into()),
            before: None,
            extra: BTreeMap::new(),
        };
        let composed = compose_keenable_query(&req).unwrap();
        assert_eq!(composed.query, "rust async");
        assert_eq!(composed.site.as_deref(), Some("docs.rs"));
        assert_eq!(composed.exclude_domains, vec!["spam.example"]);

        let multi = WebSearchRequest {
            include_domains: vec!["github.com".into(), "huggingface.co".into()],
            exclude_domains: vec![],
            ..req
        };
        let composed = compose_keenable_query(&multi).unwrap();
        assert_eq!(composed.query, "rust async site:github.com OR site:huggingface.co");
        assert!(composed.site.is_none());
    }

    #[test]
    fn parses_camel_case_provider_extras() {
        let mut extra = BTreeMap::new();
        extra.insert("mode".into(), Value::String("realtime".into()));
        extra.insert("snippetMaxLength".into(), Value::from(300));
        extra.insert("moderation".into(), Value::String("strict".into()));
        extra.insert("disableCards".into(), Value::Bool(true));
        extra.insert("fetchMaxAgeHours".into(), Value::from(24.0));
        let entry = WebProviderEntry {
            extra,
            ..WebProviderEntry::default()
        };
        let cfg = KeenableProviderConfig::from_entry(Some(&entry), Some("keen_test".into()));
        assert_eq!(cfg.mode.as_deref(), Some("realtime"));
        assert_eq!(cfg.snippet_max_length, Some(300));
        assert_eq!(cfg.moderation.as_deref(), Some("strict"));
        assert!(cfg.disable_cards);
        assert_eq!(cfg.fetch_max_age_hours, Some(24.0));
        assert_eq!(cfg.api_key.as_deref(), Some("keen_test"));
    }

    #[test]
    fn classifies_keenable_errors_with_retry_metadata() {
        let body = r#"{"error":"Rate limit exceeded","code":"rate_limit_per_second","message":"slow down","retryable":true,"retry_after_seconds":2}"#;
        let c = classify_keenable_http_error(KEENABLE_PROVIDER_ID, 429, body);
        assert_eq!(c.error.kind, WebErrorKind::RateLimited);
        assert_eq!(c.retryable, Some(true));
        assert_eq!(c.retry_after_secs, Some(2));

        let body = r#"{"error":"Bad request","code":"invalid_parameter","message":"bad site"}"#;
        let c = classify_keenable_http_error(KEENABLE_PROVIDER_ID, 400, body);
        assert_eq!(c.error.kind, WebErrorKind::InvalidRequest);
        assert!(!c.error.allows_fallback());
    }
