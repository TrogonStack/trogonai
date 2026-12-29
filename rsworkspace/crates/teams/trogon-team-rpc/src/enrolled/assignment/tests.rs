use std::num::NonZeroU32;

use trogon_peer::MessageId;
use trogon_team_nats::TrustedTeamSessionRuntime;

use super::ExpectedAssignment;
use crate::enrolled::{DirectAssignment, TrustedPeerRun, TrustedPeerRunError};

fn mapping() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-quinn".into(),
        native_session_id: "session-quinn".into(),
        caller_id: "quinn".into(),
        collaboration_ref: "checkout".into(),
    }
}

fn sender() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-remy".into(),
        native_session_id: "session-remy".into(),
        caller_id: "remy".into(),
        collaboration_ref: "checkout".into(),
    }
}

fn run() -> Result<TrustedPeerRun, TrustedPeerRunError> {
    TrustedPeerRun::new(mapping(), "checkout_lead", NonZeroU32::MIN)
}

#[test]
fn expected_assignment_rejects_self_scope_conflicts_and_sender_pins() -> Result<(), TrustedPeerRunError> {
    assert_eq!(
        run()?
            .with_expected_assignment(ExpectedAssignment::for_session(&mapping())?)
            .err(),
        Some(TrustedPeerRunError::Assignment)
    );

    let expected = ExpectedAssignment::for_session(&sender())?;
    let pinned = run()?.with_expected_assignment(expected.clone())?;
    assert!(pinned.assignment.is_some());
    assert!(pinned.sender.is_none());
    assert_eq!(pinned.check_one_shot(), Ok(()));
    assert_eq!(
        pinned.with_expected_assignment(expected.clone()).err(),
        Some(TrustedPeerRunError::Assignment)
    );

    let original = MessageId::new("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm")
        .map_err(|_| TrustedPeerRunError::Assignment)?;
    assert_eq!(
        run()?
            .with_expected_assignment(expected.clone())?
            .with_expected_reply(original, expected.sender.clone())
            .err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        run()?
            .with_direct_assignment(DirectAssignment::for_session(
                &sender(),
                "review-installed",
                "task".into()
            )?)?
            .with_expected_assignment(expected.clone())
            .err(),
        Some(TrustedPeerRunError::Assignment)
    );

    let multi = TrustedPeerRun::new(
        mapping(),
        "checkout_lead",
        NonZeroU32::new(2).ok_or(TrustedPeerRunError::Assignment)?,
    )?;
    assert_eq!(
        multi.with_expected_assignment(expected).err(),
        Some(TrustedPeerRunError::Assignment)
    );

    for field in ["team", "collaboration", "tenant"] {
        let mut other = sender();
        match field {
            "team" => other.team_id = "other".into(),
            "collaboration" => other.collaboration_ref = "other".into(),
            _ => other.tenant_id = "other".into(),
        }
        assert_eq!(
            run()?
                .with_expected_assignment(ExpectedAssignment::for_session(&other)?)
                .err(),
            Some(TrustedPeerRunError::Assignment)
        );
    }
    Ok(())
}
