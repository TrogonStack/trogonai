use trogon_sandbox_contract::{CancelCommandLaunchResponse, LaunchKey, LeaseError, RunCommandRequest};
use wiremock::matchers::{method, path};
use wiremock::{Match, Mock, MockServer, ResponseTemplate};

use super::controlled_tests::{Controlled, controlled, controlled_request};
use super::scripted_store_tests::{Fault, Op};
use super::{Script, TestResult, exited, mount_script};
use crate::exec::command_phase::CommandPhase;
use crate::exec::command_record::CommandRecord;
use crate::exec::constants::{LAUNCH_SCRIPT, SETTLE_ABANDONED_PREPARING_SCRIPT};

const KEY: &str = "abandoned";

async fn mount_proof(server: &MockServer, reply: Vec<u8>) {
    mount_script(server, SETTLE_ABANDONED_PREPARING_SCRIPT, reply).await;
}

async fn launches(c: &Controlled) -> Result<usize, Box<dyn std::error::Error>> {
    let requests = c.server.received_requests().await.ok_or("requests are not recorded")?;
    Ok(requests
        .iter()
        .filter(|request| Script(LAUNCH_SCRIPT).matches(request))
        .count())
}

fn pending_bootstrap(error: &LeaseError) -> bool {
    matches!(error, LeaseError::Backend { message } if message.contains("pending its original native bootstrap"))
}

fn failed_before_start(error: &LeaseError) -> bool {
    matches!(error, LeaseError::Backend { message } if message.contains("failed before its command started"))
}

fn canceled(error: &LeaseError) -> bool {
    matches!(error, LeaseError::InvalidSpec { .. })
}

fn pending_bootstrap_response(response: &CancelCommandLaunchResponse) -> bool {
    matches!(response, CancelCommandLaunchResponse::Pending { message } if message.contains("bootstrap"))
}

fn record(c: &Controlled) -> Result<CommandRecord, Box<dyn std::error::Error>> {
    c.store
        .record(&c.owner, &LaunchKey::new(KEY)?)
        .ok_or_else(|| "the record must exist".into())
}

#[tokio::test]
async fn an_abandoned_preparing_launch_is_proven_empty_and_ends_as_failed() -> TestResult {
    let c = controlled().await?;
    mount_proof(&c.server, exited(0)?).await;
    let seeded = c.seed(KEY, CommandPhase::Preparing, false, false)?;
    let result = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(&result, Err(error) if failed_before_start(error)),
        "{result:?}"
    );
    let after = record(&c)?;
    assert_eq!(after.phase, CommandPhase::Failed);
    assert_eq!(after.execution_id, seeded.execution_id);
    assert!(after.execution.is_none());
    assert_eq!(launches(&c).await?, 0);

    let retried = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(&retried, Err(error) if failed_before_start(error)),
        "{retried:?}"
    );
    assert_eq!(launches(&c).await?, 0);
    assert_eq!(
        c.exec
            .cancel_controlled(&c.sandbox, &c.cancel_request(KEY)?, c.owner.clone())
            .await,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    Ok(())
}

#[tokio::test]
async fn an_abandoned_preparing_launch_ends_canceled_when_cancellation_reached_it_first() -> TestResult {
    for cancel_first in [false, true] {
        let c = controlled().await?;
        mount_proof(&c.server, exited(0)?).await;
        c.seed(KEY, CommandPhase::Preparing, cancel_first, false)?;
        if cancel_first {
            let result = c
                .exec
                .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
                .await;
            assert!(matches!(&result, Err(error) if canceled(error)), "{result:?}");
        } else {
            assert_eq!(
                c.exec
                    .cancel_controlled(&c.sandbox, &c.cancel_request(KEY)?, c.owner.clone())
                    .await,
                CancelCommandLaunchResponse::Canceled { execution_id: None }
            );
        }
        let after = record(&c)?;
        assert_eq!(after.phase, CommandPhase::Canceled);
        assert!(after.cancel_requested);
        assert!(after.execution.is_none());
        assert_eq!(launches(&c).await?, 0);
        let retried = c
            .exec
            .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
            .await;
        assert!(matches!(&retried, Err(error) if canceled(error)), "{retried:?}");
        assert_eq!(launches(&c).await?, 0);
    }
    Ok(())
}

#[tokio::test]
async fn an_unproven_abandoned_preparing_launch_stays_pending_for_retry_and_cancellation() -> TestResult {
    for reply in [Some(exited(1)?), None] {
        let c = controlled().await?;
        if let Some(reply) = reply {
            mount_proof(&c.server, reply).await;
        } else {
            Mock::given(method("POST"))
                .and(path("/process.Process/Start"))
                .and(Script(SETTLE_ABANDONED_PREPARING_SCRIPT))
                .respond_with(ResponseTemplate::new(500))
                .mount(&c.server)
                .await;
        }
        c.seed(KEY, CommandPhase::Preparing, false, false)?;
        let retried = c
            .exec
            .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
            .await;
        assert!(
            matches!(&retried, Err(error) if pending_bootstrap(error)),
            "{retried:?}"
        );
        assert_eq!(record(&c)?.phase, CommandPhase::Preparing);
        let cancel = c
            .exec
            .cancel_controlled(&c.sandbox, &c.cancel_request(KEY)?, c.owner.clone())
            .await;
        assert!(pending_bootstrap_response(&cancel), "{cancel:?}");
        let after = record(&c)?;
        assert_eq!(after.phase, CommandPhase::Preparing);
        assert!(after.cancel_requested);
        let retried = c
            .exec
            .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
            .await;
        assert!(
            matches!(&retried, Err(error) if pending_bootstrap(error)),
            "{retried:?}"
        );
        assert_eq!(launches(&c).await?, 0);
    }
    Ok(())
}

#[tokio::test]
async fn an_unproven_abandoned_preparing_launch_settles_once_the_guest_proves_empty() -> TestResult {
    let c = controlled().await?;
    mount_proof(&c.server, exited(1)?).await;
    c.seed(KEY, CommandPhase::Preparing, false, false)?;
    let retried = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(&retried, Err(error) if pending_bootstrap(error)),
        "{retried:?}"
    );
    c.server.reset().await;
    mount_proof(&c.server, exited(0)?).await;
    assert_eq!(
        c.exec
            .cancel_controlled(&c.sandbox, &c.cancel_request(KEY)?, c.owner.clone())
            .await,
        CancelCommandLaunchResponse::Canceled { execution_id: None }
    );
    assert_eq!(record(&c)?.phase, CommandPhase::Canceled);
    assert_eq!(launches(&c).await?, 0);
    Ok(())
}

#[tokio::test]
async fn an_abandoned_preparing_settlement_that_cannot_be_recorded_stays_pending() -> TestResult {
    let c = controlled().await?;
    mount_proof(&c.server, exited(0)?).await;
    c.seed(KEY, CommandPhase::Preparing, false, false)?;
    c.store.script(Op::Replace, [Fault::Fail]);
    let retried = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(&retried, Err(error) if pending_bootstrap(error)),
        "{retried:?}"
    );
    assert_eq!(record(&c)?.phase, CommandPhase::Preparing);

    let c = controlled().await?;
    mount_proof(&c.server, exited(0)?).await;
    c.seed(KEY, CommandPhase::Preparing, false, false)?;
    c.store.script(Op::Replace, [Fault::Pass, Fault::Fail]);
    let cancel = c
        .exec
        .cancel_controlled(&c.sandbox, &c.cancel_request(KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(cancel, CancelCommandLaunchResponse::Pending { .. }),
        "{cancel:?}"
    );
    assert_eq!(record(&c)?.phase, CommandPhase::Preparing);
    assert_eq!(launches(&c).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_record_that_moves_on_while_preparing_is_settled_is_not_overwritten() -> TestResult {
    let c = controlled().await?;
    mount_proof(&c.server, exited(0)?).await;
    c.seed(KEY, CommandPhase::Preparing, false, false)?;
    c.store.script(
        Op::Replace,
        [Fault::Rewrite(|record| record.phase = CommandPhase::Bound)],
    );
    let retried = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
        .await;
    assert!(
        matches!(&retried, Err(error) if pending_bootstrap(error)),
        "{retried:?}"
    );
    assert_eq!(record(&c)?.phase, CommandPhase::Bound);
    assert_eq!(launches(&c).await?, 0);
    Ok(())
}

#[tokio::test]
async fn an_abandoned_preparing_record_for_another_command_is_refused_without_touching_the_guest() -> TestResult {
    let c = controlled().await?;
    c.seed(KEY, CommandPhase::Preparing, false, false)?;
    let other = RunCommandRequest {
        command: vec!["other".to_owned()],
        ..controlled_request(KEY)?
    };
    let result = c.exec.start_controlled(&c.sandbox, &other, c.owner.clone()).await;
    assert!(matches!(&result, Err(error) if canceled(error)), "{result:?}");
    assert_eq!(record(&c)?.phase, CommandPhase::Preparing);
    let requests = c.server.received_requests().await.ok_or("requests are not recorded")?;
    assert!(
        !requests
            .iter()
            .any(|request| Script(SETTLE_ABANDONED_PREPARING_SCRIPT).matches(request)),
        "a mismatched launch key must not touch the guest"
    );
    Ok(())
}

#[tokio::test]
async fn a_concurrent_cancellation_while_preparing_is_settled_ends_it_canceled() -> TestResult {
    let c = controlled().await?;
    mount_proof(&c.server, exited(0)?).await;
    c.seed(KEY, CommandPhase::Preparing, false, false)?;
    c.store
        .script(Op::Replace, [Fault::Rewrite(|record| record.cancel_requested = true)]);
    let retried = c
        .exec
        .start_controlled(&c.sandbox, &controlled_request(KEY)?, c.owner.clone())
        .await;
    assert!(matches!(&retried, Err(error) if canceled(error)), "{retried:?}");
    let after = record(&c)?;
    assert_eq!(after.phase, CommandPhase::Canceled);
    assert!(after.cancel_requested);
    assert_eq!(launches(&c).await?, 0);
    Ok(())
}
