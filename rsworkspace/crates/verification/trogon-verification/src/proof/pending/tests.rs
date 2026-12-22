use super::*;

#[test]
fn completed_checks_never_propose_another_timeout() {
    let check = Check {
        revision: 1,
        grant: ProofCheckGrant {
            authorization: Some(AuthorizeCheck {
                deadline: 120,
                ..Default::default()
            }),
            ..Default::default()
        },
        outcome: Some(Fact::ClaimSupportVerified(RecordSupport::default())),
    };
    assert!(pending_check(&check.grant, Some(&check), 121).is_none());
}
