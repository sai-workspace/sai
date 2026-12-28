use super::*;

#[test]
fn edits_keenable_fields_and_masks_secret() {
    let mut cfg = WebConfig::default();
    WebSettingField::KeenableApiKey
        .apply_text(&mut cfg, "keen_secret_token_1234")
        .unwrap();
    assert_eq!(
        cfg.provider_entry(KEENABLE_PROVIDER_ID).api_key.as_deref(),
        Some("keen_secret_token_1234")
    );
    let masked = WebSettingField::KeenableApiKey.short_value_styled(&cfg, UiLang::Zh);
    assert_eq!(masked, "keen…1234");

    WebSettingField::KeenableMode
        .apply_text(&mut cfg, "realtime")
        .unwrap();
    assert_eq!(keenable_extra(&cfg, "mode"), Some(&json!("realtime")));
    WebSettingField::SearchProvider
        .apply_text(&mut cfg, "keenable")
        .unwrap();
    assert_eq!(cfg.search_provider, "keenable");
}

#[test]
fn step_cycles_providers_and_moderation() {
    let mut cfg = WebConfig::default();
    WebSettingField::SearchProvider
        .step_adjust(&mut cfg, 1, UiLang::Zh)
        .unwrap();
    assert_eq!(cfg.search_provider, "keenable");
    WebSettingField::KeenableModeration
        .step_adjust(&mut cfg, 1, UiLang::Zh)
        .unwrap();
    assert_eq!(keenable_extra(&cfg, "moderation"), Some(&json!("moderate")));
    WebSettingField::KeenableModeration
        .step_adjust(&mut cfg, 1, UiLang::Zh)
        .unwrap();
    assert_eq!(keenable_extra(&cfg, "moderation"), Some(&json!("strict")));
    WebSettingField::KeenableModeration
        .step_adjust(&mut cfg, 1, UiLang::Zh)
        .unwrap();
    assert_eq!(keenable_extra(&cfg, "moderation"), None);
}
