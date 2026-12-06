use super::*;

fn request(level: &str, availability: EffortAvailability) -> EffortRequest {
    effort_request(
        ModelId::new("vendor/current").unwrap(),
        ReasoningEffort::Auto,
        availability,
        level,
    )
}

#[test]
fn effort_admits_exact_capability_names_and_default_without_aliases() {
    let levels = vec![
        ReasoningEffort::Auto,
        "future-tier".parse().unwrap(),
        "max".parse().unwrap(),
    ];
    for level in &levels {
        assert_eq!(
            request(level.display_label(), EffortAvailability::Ready(levels.clone())),
            EffortRequest::Apply(level.clone())
        );
    }
    for invalid in [
        "HIGH",
        "auto",
        "future",
        "future-tier extra",
        "future-tier\nextra",
        "xhigh",
    ] {
        assert!(matches!(
            request(invalid, EffortAvailability::Ready(levels.clone())),
            EffortRequest::Notice(_)
        ));
    }
    assert!(matches!(
        request("", EffortAvailability::Ready(levels)),
        EffortRequest::Menu { .. }
    ));
}

#[test]
fn missing_capability_evidence_never_admits_even_default_or_a_menu() {
    for availability in [
        EffortAvailability::Loading,
        EffortAvailability::Unavailable,
        EffortAvailability::Ready(Vec::new()),
    ] {
        for level in ["", "default", "high"] {
            assert!(matches!(request(level, availability.clone()), EffortRequest::Notice(_)));
        }
    }
}
