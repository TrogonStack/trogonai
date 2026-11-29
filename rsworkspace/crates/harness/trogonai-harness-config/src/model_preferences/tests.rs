use super::*;

fn model(name: &str) -> SettingsModel {
    SettingsModel::new(name).expect("a plain model name is one a file can hold")
}

#[test]
fn model_preferences_are_bounded_and_provider_keyed() {
    let mut preferences = ModelPreferences::new();
    preferences
        .set(ProviderId::Gateway, model("gateway/model"))
        .expect("gateway fits");
    preferences
        .set(ProviderId::Codex, model("gpt-5.4"))
        .expect("codex fits");
    preferences
        .set(ProviderId::Codex, model("gpt-5.6"))
        .expect("codex update fits");

    assert_eq!(
        preferences.get(ProviderId::Gateway).map(SettingsModel::as_str),
        Some("gateway/model")
    );
    assert_eq!(
        preferences.get(ProviderId::Codex).map(SettingsModel::as_str),
        Some("gpt-5.6")
    );
    assert!(preferences.get(ProviderId::Grok).is_none());
    assert_eq!(preferences.count(), 2);
}

#[test]
fn a_merge_keeps_what_the_stronger_file_stated() {
    let mut current = ModelPreferences::new();
    current
        .set(ProviderId::Gateway, model("current/gateway"))
        .expect("gateway fits");
    current
        .set(ProviderId::Codex, model("current-codex"))
        .expect("codex fits");
    current.set(ProviderId::Grok, model("current-grok")).expect("grok fits");

    let mut incoming = ModelPreferences::new();
    incoming
        .set(ProviderId::Gateway, model("incoming/gateway"))
        .expect("gateway fits");

    current.merge(incoming).expect("merge fits");

    assert_eq!(
        current.get(ProviderId::Gateway).map(SettingsModel::as_str),
        Some("incoming/gateway")
    );
    assert_eq!(
        current.get(ProviderId::Codex).map(SettingsModel::as_str),
        Some("current-codex")
    );
    assert_eq!(
        current.get(ProviderId::Grok).map(SettingsModel::as_str),
        Some("current-grok")
    );
}

#[test]
fn too_many_distinct_providers_are_refused() {
    let mut preferences = ModelPreferences::new();
    for index in 0..MAX_PREFERENCES {
        preferences
            .set(
                ProviderId::parse(&format!("custom-{index}")).expect("a configured name"),
                model("one/model"),
            )
            .expect("under the cap fits");
    }
    assert!(matches!(
        preferences.set(
            ProviderId::parse("custom-overflow").expect("a configured name"),
            model("one/model"),
        ),
        Err(TooManyModelPreferencesError)
    ));
}
