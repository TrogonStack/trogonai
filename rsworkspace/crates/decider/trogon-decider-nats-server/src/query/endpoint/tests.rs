use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_identity_types::SubjectPrincipalId;
use trogon_nats::MAX_SUBJECT_TOKENS;

use super::{QueryEndpoint, QueryEndpointError, QuerySubjectError};
use crate::constants::DEFAULT_SUBJECT_PREFIX;
use crate::endpoint::SubjectPrefix;
use crate::tenant_position::TenantPosition;

fn endpoint() -> QueryEndpoint {
    QueryEndpoint::new(
        SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("a token"),
        TenantPosition::Absent,
        "FileImportService",
        "GetFileImport",
    )
    .expect("a conformant subject")
}

fn principal(kind: PrincipalKind, id: &str) -> CommandPrincipal {
    CommandPrincipal::new(kind, PrincipalId::new(id).expect("an id"))
}

fn dotted_prefix(tokens: usize) -> SubjectPrefix {
    SubjectPrefix::new(core::iter::repeat_n("seg", tokens).collect::<Vec<_>>().join("."))
        .expect("a short dotted prefix is a token")
}

#[test]
fn the_subscription_names_the_service_and_method() {
    assert_eq!(endpoint().subscription(), "decider.*.*.FileImportService.GetFileImport");
}

#[test]
fn a_tenant_wildcard_leads_the_subscription() {
    let endpoint = QueryEndpoint::new(
        SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("a token"),
        TenantPosition::Wildcard,
        "FileImportService",
        "GetFileImport",
    )
    .expect("a conformant subject");

    assert_eq!(endpoint.subscription(), "*.decider.*.*.FileImportService.GetFileImport");
}

#[test]
fn every_principal_kind_is_read_from_the_query_subject() {
    let endpoint = endpoint();

    for (subject, expected) in [
        (
            "decider.agent.alice.FileImportService.GetFileImport",
            principal(PrincipalKind::Agent, "alice"),
        ),
        (
            "decider.person.bob.FileImportService.GetFileImport",
            principal(PrincipalKind::Person, "bob"),
        ),
        (
            "decider.service.board.FileImportService.GetFileImport",
            principal(PrincipalKind::Service, "board"),
        ),
    ] {
        assert_eq!(
            endpoint.derive_principal(subject).expect("a principal"),
            expected,
            "{subject}"
        );
    }
}

#[test]
fn a_subject_naming_another_service_or_method_is_outside_the_endpoint() {
    let endpoint = endpoint();

    for subject in [
        "decider.agent.alice.OtherService.GetFileImport",
        "decider.agent.alice.FileImportService.OtherMethod",
        "decider.agent.alice.FileImportService.GetFileImport.extra",
        "other.agent.alice.FileImportService.GetFileImport",
    ] {
        assert!(
            matches!(
                endpoint.derive_principal(subject),
                Err(QuerySubjectError::OutsideEndpoint { .. })
            ),
            "{subject}"
        );
    }
}

#[test]
fn a_hashed_principal_id_is_read_as_the_token_it_carries() {
    let hashed = SubjectPrincipalId::from(&PrincipalId::new("board.eu").expect("an id"));

    assert_eq!(
        endpoint()
            .derive_principal(&format!("decider.service.{hashed}.FileImportService.GetFileImport"))
            .expect("an edge carries an id that is not one token in its hashed form"),
        principal(PrincipalKind::Service, hashed.as_str())
    );
}

#[test]
fn a_shared_host_reads_the_principal_after_the_tenant_token() {
    let endpoint = QueryEndpoint::new(
        SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("a token"),
        TenantPosition::Wildcard,
        "FileImportService",
        "GetFileImport",
    )
    .expect("a conformant subject");

    assert_eq!(
        endpoint
            .derive_principal("acme.decider.service.board.FileImportService.GetFileImport")
            .expect("a principal"),
        principal(PrincipalKind::Service, "board")
    );
}

#[test]
fn a_service_or_method_that_is_not_a_token_is_refused() {
    let prefix = SubjectPrefix::new(DEFAULT_SUBJECT_PREFIX).expect("a token");

    assert!(matches!(
        QueryEndpoint::new(prefix.clone(), TenantPosition::Absent, "Bad*Service", "GetFileImport"),
        Err(QueryEndpointError::Token { role: "service", .. })
    ));
    assert!(matches!(
        QueryEndpoint::new(prefix, TenantPosition::Absent, "FileImportService", "Get.File"),
        Err(QueryEndpointError::Token { role: "method", .. })
    ));
}

#[test]
fn a_kind_token_that_is_no_principal_kind_is_refused() {
    assert!(matches!(
        endpoint().derive_principal("decider.robot.alice.FileImportService.GetFileImport"),
        Err(QuerySubjectError::Principal { .. })
    ));
}

#[test]
fn a_subject_over_the_token_budget_is_refused_at_startup() {
    let error = QueryEndpoint::new(
        dotted_prefix(MAX_SUBJECT_TOKENS - 2),
        TenantPosition::Absent,
        "FileImportService",
        "GetFileImport",
    )
    .expect_err("the query subject is over the token budget");

    assert!(matches!(error, QueryEndpointError::Subject { .. }), "{error}");
}
