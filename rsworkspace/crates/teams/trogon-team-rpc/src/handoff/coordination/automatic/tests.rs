use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

#[test]
fn authorization_is_exact_and_never_retroactive() -> anyhow::Result<()> {
    let terms = PrivateRoleTarget::try_from(peer::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(3),
        required_capabilities: vec!["verify".into()],
    })?;
    let mut policy = PrivateOfferPolicy {
        scope: PrivateOfferScope {
            tenant_id: "demo".into(),
            project_id: "shop".into(),
            team_id: "checkout".into(),
            sender_agent_id: "sender".into(),
            recipient_agent_id: "worker".into(),
            role_id: "reviewer".into(),
        },
        sender_revision: 2,
        recipient_revision: 4,
        max_budget: 3,
        required_capabilities: vec!["verify".into()],
        valid_from_ms: 1000,
        expires_at_ms: 2000,
    };
    assert!(covers(&policy, &terms, 2, 4, 1000, 1999));
    assert!(!covers(&policy, &terms, 2, 4, 999, 1001));
    assert!(!covers(&policy, &terms, 2, 4, 1000, 2000));
    assert!(!covers(&policy, &terms, 1, 4, 1000, 1001));
    assert!(!covers(&policy, &terms, 2, 5, 1000, 1001));
    policy.max_budget = 2;
    assert!(!covers(&policy, &terms, 2, 4, 1000, 1001));
    policy.max_budget = 3;
    policy.required_capabilities.clear();
    assert!(!covers(&policy, &terms, 2, 4, 1000, 1001));
    Ok(())
}
