use super::*;

fn denied(pid: u32, start: Option<&str>, anchor_class: DeniedAnchorClass) -> CensusPermissionDiagnostic {
    CensusPermissionDiagnostic {
        kind: "census_permission_denied".into(),
        code: "EACCES".into(),
        pid,
        start: start.map(str::to_owned),
        anchor_class,
        retained: Vec::new(),
        candidates: Vec::new(),
        verified: Vec::new(),
        retained_count: 0,
        candidate_count: 0,
    }
}

fn identity(pid: u32, start: &str) -> Identity {
    Identity {
        pid,
        start: start.into(),
    }
}

fn denial(pid: u32, start: Option<&str>) -> DeniedIdentity {
    DeniedIdentity {
        pid,
        start: start.map(str::to_owned),
    }
}

#[test]
fn census_retry_allows_a_bounded_transient_unknown_process() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    assert_eq!(census_retry(&diagnostic, &[], &[], 3), CensusRetry::Transient);
}

#[test]
fn census_retry_allows_a_transient_process_with_an_unknown_start_once() {
    let diagnostic = denied(79, None, DeniedAnchorClass::Unknown);
    assert_eq!(census_retry(&diagnostic, &[], &[], 3), CensusRetry::Transient);
}

#[test]
fn census_retry_refuses_once_the_retry_budget_is_spent() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let prior = denial(79, Some("200"));
    assert_eq!(
        census_retry(&diagnostic, &[], std::slice::from_ref(&prior), 2),
        CensusRetry::Transient
    );
    assert_eq!(
        census_retry(&diagnostic, &[], std::slice::from_ref(&prior), 0),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_uses_only_an_exact_fresh_anchor_identity() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let exact = identity(79, "200");
    assert_eq!(
        census_retry(&diagnostic, std::slice::from_ref(&exact), &[], 2),
        CensusRetry::FreshAnchor
    );
}

#[test]
fn census_retry_refuses_pid_reuse_of_a_fresh_anchor() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let reused = identity(79, "100");
    assert_eq!(
        census_retry(&diagnostic, std::slice::from_ref(&reused), &[], 2),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_refuses_an_unknown_start_against_a_fresh_anchor_pid() {
    let diagnostic = denied(79, None, DeniedAnchorClass::Unknown);
    let anchor = identity(79, "100");
    assert_eq!(
        census_retry(&diagnostic, std::slice::from_ref(&anchor), &[], 2),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_refuses_pid_reuse_of_a_previous_denial() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let prior = denial(79, Some("100"));
    assert_eq!(
        census_retry(&diagnostic, &[], std::slice::from_ref(&prior), 2),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_refuses_pid_reuse_when_a_prior_start_is_unknown() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let prior = denial(79, None);
    assert_eq!(
        census_retry(&diagnostic, &[], std::slice::from_ref(&prior), 2),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_refuses_pid_reuse_when_the_current_start_is_unknown() {
    let diagnostic = denied(79, None, DeniedAnchorClass::Unknown);
    let prior = denial(79, Some("100"));
    assert_eq!(
        census_retry(&diagnostic, &[], std::slice::from_ref(&prior), 2),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_refuses_pid_reuse_across_non_consecutive_denials() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let denials = [denial(79, Some("100")), denial(80, Some("300"))];
    assert_eq!(census_retry(&diagnostic, &[], &denials, 2), CensusRetry::Refuse);
}

#[test]
fn census_retry_checks_a_prior_denial_conflict_before_an_exact_anchor_match() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let exact = identity(79, "200");
    let prior = denial(79, Some("100"));
    assert_eq!(
        census_retry(
            &diagnostic,
            std::slice::from_ref(&exact),
            std::slice::from_ref(&prior),
            2
        ),
        CensusRetry::Refuse
    );
}

#[test]
fn census_retry_checks_fresh_anchor_conflicts_before_an_exact_anchor_match() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Unknown);
    let fresh = [identity(79, "200"), identity(79, "100")];
    assert_eq!(census_retry(&diagnostic, &fresh, &[], 2), CensusRetry::Refuse);
}

#[test]
fn census_retry_refuses_a_denied_anchor_pid_without_an_exact_identity() {
    let diagnostic = denied(79, Some("200"), DeniedAnchorClass::Candidate);
    let anchor = identity(79, "100");
    assert_eq!(
        census_retry(&diagnostic, std::slice::from_ref(&anchor), &[], 2),
        CensusRetry::Refuse
    );
}
