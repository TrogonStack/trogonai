use std::time::Duration;

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicySubject;

use super::*;

#[test]
fn grant_expiry_is_pinned_and_requires_a_remaining_proof_window() {
    let expiry = Timestamp {
        seconds: 120,
        nanos: 500_000_000,
        ..Default::default()
    };
    let pinned = UNIX_EPOCH + Duration::from_millis(120_500);
    let now = UNIX_EPOCH + Duration::from_secs(119);
    assert!(matches_expiry(&expiry, pinned, now));
    assert!(!matches_expiry(&expiry, pinned + Duration::from_nanos(1), now));
    assert!(!matches_expiry(&expiry, pinned, now + Duration::from_secs(1)));
    assert!(!matches_expiry(&expiry, pinned, pinned));
    assert!(!matches_expiry(
        &Timestamp {
            seconds: 120,
            nanos: -1,
            ..Default::default()
        },
        pinned,
        now
    ));
}

#[test]
fn session_permission_requires_an_existing_policy_for_the_agent_or_a_node() {
    let mut permit = PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: PolicySubject {
            subject: Some(Subject::AgentId(Box::new(AgentId { value: "agent".into() }))),
        }
        .into(),
        stream_revision: 1,
    };
    assert!(session_permit(&permit, "agent"));
    assert!(!session_permit(&permit, "other"));
    permit.subject.get_or_insert_default().subject = Some(Subject::Node(Box::new(NodeId { value: "node".into() })));
    assert!(session_permit(&permit, "agent"));
    permit.kind = PolicyRuleKind::AgentBudget.into();
    assert!(!session_permit(&permit, "agent"));
    permit.kind = PolicyRuleKind::ConnectionPermission.into();
    permit.stream_revision = 0;
    assert!(!session_permit(&permit, "agent"));
    permit.stream_revision = 1;
    permit.subject.get_or_insert_default().subject = None;
    assert!(!session_permit(&permit, "agent"));
}
