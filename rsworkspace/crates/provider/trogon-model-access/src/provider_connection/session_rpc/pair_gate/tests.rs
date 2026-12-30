use std::num::NonZeroU32;
use std::time::Duration;

use trogon_team_nats::TrustedTeamSessionRuntime;
use trogon_team_rpc::{DirectAssignment, ExpectedAssignment, TrustedPeerRun, TrustedPeerRunError};

use super::PairGate;

fn runtime(caller: &str) -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: format!("installed-{caller}"),
        native_session_id: format!("session-{caller}"),
        caller_id: caller.into(),
        collaboration_ref: "checkout".into(),
    }
}

#[tokio::test]
async fn both_ready_routes_must_agree_before_either_worker_proceeds() -> Result<(), TrustedPeerRunError> {
    let sender = TrustedPeerRun::new(runtime("quinn"), "lead", NonZeroU32::MIN)?.with_direct_assignment(
        DirectAssignment::for_session(&runtime("remy"), "review", "task".into())?,
    )?;
    for (project, reviewer, author, accepted) in [
        ("shop", "remy", "quinn", true),
        ("other", "remy", "quinn", false),
        ("shop", "sage", "quinn", false),
        ("shop", "remy", "sage", false),
    ] {
        let receiver = TrustedPeerRun::new(runtime(reviewer), "reviewer", NonZeroU32::MIN)?
            .with_expected_assignment(ExpectedAssignment::for_session(&runtime(author))?)?;
        let (left, right) = PairGate::channel();
        let (sent, received) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(left.confirm("shop", &sender), right.confirm(project, &receiver))
        })
        .await
        .expect("both workers must finish even on mismatch");
        for result in [sent, received] {
            if accepted {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(TrustedPeerRunError::Assignment)));
            }
        }
    }
    let (left, right) = PairGate::channel();
    let waiting = left.confirm("shop", &sender);
    tokio::pin!(waiting);
    tokio::select! {
        biased;
        _ = &mut waiting => panic!("one worker cannot start the exchange"),
        () = std::future::ready(()) => {}
    }
    drop(right);
    let result = tokio::time::timeout(Duration::from_secs(1), waiting).await.unwrap();
    assert!(matches!(result, Err(TrustedPeerRunError::Assignment)));
    Ok(())
}
