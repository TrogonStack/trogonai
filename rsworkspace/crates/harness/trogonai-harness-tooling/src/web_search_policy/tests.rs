use super::*;

fn admitted_features() -> BackendCapabilities {
    BackendCapabilities {
        max_uses: BackendFeatureMode::BestEffort,
        allowed_domains: BackendFeatureMode::PassThrough,
        blocked_domains: BackendFeatureMode::PassThrough,
        ordered_sources: true,
        usage: true,
        terminal_incomplete: true,
        timeout: true,
        cancellation: true,
        result_bounds: BackendFeatureMode::PostFilter,
    }
}

fn primary() -> SearchBackendId {
    SearchBackendId::new("test.primary")
}

fn secondary() -> SearchBackendId {
    SearchBackendId::new("test.secondary")
}

fn asking_for_allowed_domains() -> RequestedFilters {
    RequestedFilters {
        allowed_domains: true,
        blocked_domains: false,
    }
}

#[test]
fn a_build_that_was_given_no_backend_cannot_search_the_web() {
    assert!(
        WebSearchPolicy::default()
            .select_backend(RequestedFilters::default())
            .is_none()
    );
}

#[test]
fn a_feature_a_backend_did_not_claim_is_a_feature_it_does_not_have() {
    let unsupported = BackendPolicy {
        id: primary(),
        features: BackendCapabilities {
            allowed_domains: BackendFeatureMode::Unsupported,
            ..admitted_features()
        },
    };

    assert!(!unsupported.can_satisfy(asking_for_allowed_domains()));
    assert!(unsupported.can_satisfy(RequestedFilters {
        allowed_domains: false,
        blocked_domains: true,
    }));
}

#[test]
fn a_backend_that_cannot_honour_the_filter_is_passed_over_for_one_that_can() {
    let policy = WebSearchPolicy {
        preferred_backends: vec![primary(), secondary()],
        backend_policies: vec![
            BackendPolicy {
                id: primary(),
                features: BackendCapabilities {
                    allowed_domains: BackendFeatureMode::Unsupported,
                    ..admitted_features()
                },
            },
            BackendPolicy {
                id: secondary(),
                features: admitted_features(),
            },
        ],
        ..WebSearchPolicy::default()
    };

    let selected = policy
        .select_backend(asking_for_allowed_domains())
        .expect("the second backend can honour the filter");
    assert_eq!(selected.id, secondary());
}

#[test]
fn a_filter_nobody_can_honour_stops_the_search_rather_than_widening_it() {
    let policy = WebSearchPolicy {
        preferred_backends: vec![primary()],
        backend_policies: vec![BackendPolicy {
            id: primary(),
            features: BackendCapabilities {
                allowed_domains: BackendFeatureMode::Unsupported,
                ..admitted_features()
            },
        }],
        ..WebSearchPolicy::default()
    };

    assert!(policy.select_backend(asking_for_allowed_domains()).is_none());
}

#[test]
fn filtering_the_results_afterwards_is_not_honouring_the_filter() {
    let backend = BackendPolicy {
        id: secondary(),
        features: BackendCapabilities {
            blocked_domains: BackendFeatureMode::PostFilter,
            ..admitted_features()
        },
    };

    assert!(!backend.can_satisfy(RequestedFilters {
        allowed_domains: false,
        blocked_domains: true,
    }));
}

#[test]
fn a_run_that_relaxed_its_filters_does_not_search_with_them_at_all() {
    let policy = WebSearchPolicy {
        strict_filters: false,
        preferred_backends: vec![primary()],
        backend_policies: vec![BackendPolicy {
            id: primary(),
            features: admitted_features(),
        }],
        ..WebSearchPolicy::default()
    };

    assert!(policy.select_backend(asking_for_allowed_domains()).is_none());
    assert!(
        policy
            .select_backend(RequestedFilters::default())
            .is_some_and(|backend| backend.id == primary())
    );
}

#[test]
fn a_backend_holding_back_one_feature_is_not_admitted_at_all() {
    let admitted = BackendPolicy {
        id: primary(),
        features: admitted_features(),
    };
    let silent = BackendPolicy {
        id: secondary(),
        features: BackendCapabilities {
            cancellation: false,
            ..admitted_features()
        },
    };

    assert!(has_admitted_backend(&[admitted.clone(), silent.clone()]));
    assert!(!has_admitted_backend(&[silent]));
    assert!(!has_admitted_backend(&[]));
    assert!(admitted.can_satisfy(RequestedFilters::default()));
}
