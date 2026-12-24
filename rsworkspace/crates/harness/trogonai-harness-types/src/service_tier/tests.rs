use super::*;

#[test]
fn premium_latency_requires_an_explicit_valid_opt_in() {
    assert_eq!(ServiceTierPreference::default(), ServiceTierPreference::Off);
    for raw in ["1", "true", "ON", " yes\t"] {
        assert_eq!(
            ServiceTierPreference::parse_override(raw),
            Some(ServiceTierPreference::Ultrafast)
        );
    }
    for raw in ["0", "false", "OFF", " no\r\n"] {
        assert_eq!(
            ServiceTierPreference::parse_override(raw),
            Some(ServiceTierPreference::Off)
        );
    }
    for raw in ["", "premium", "\u{a0}true", "true\u{b}"] {
        assert_eq!(ServiceTierPreference::parse_override(raw), None);
    }
}

#[test]
fn a_process_override_never_changes_the_durable_baseline() {
    for baseline in [ServiceTierPreference::Off, ServiceTierPreference::Ultrafast] {
        let temporary = ServiceTierPreference::from_enabled(!baseline.enabled());
        let selection = ServiceTierSelection {
            persisted: baseline,
            process_override: Some(temporary),
        };
        assert_eq!(selection.effective(), temporary);
        assert_eq!(selection.persisted, baseline);
    }
}

#[test]
fn serving_is_confirmed_only_by_the_provider() {
    let asked = ServiceTierPreference::Ultrafast;
    assert_eq!(
        PremiumServingStatus::resolve(asked, None),
        PremiumServingStatus::Unconfirmed
    );
    assert_eq!(
        PremiumServingStatus::resolve(asked, ServedServiceTier::parse("unknown")),
        PremiumServingStatus::Unconfirmed
    );
    assert_eq!(
        PremiumServingStatus::resolve(asked, Some(ServedServiceTier::Priority)),
        PremiumServingStatus::Downgraded(ServedServiceTier::Priority)
    );
    assert_eq!(
        PremiumServingStatus::resolve(asked, Some(ServedServiceTier::Ultrafast)),
        PremiumServingStatus::Confirmed
    );
}
