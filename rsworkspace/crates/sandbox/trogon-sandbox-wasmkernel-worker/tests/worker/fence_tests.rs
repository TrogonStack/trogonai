//! Who gets an answer for a lease, and what a request may ask of it.

use serde_json::{Value, json};
use trogon_sandbox_contract::{
    DispatchAttemptId, DispatchTarget, KillCommandResponse, LeaseAttemptIdentity, LeaseEpoch, LeaseError, LeaseId,
    PollCommandResponse, ProviderCleanupResponse, ProviderDispatchReply, RunCommandResponse, StopCommandResponse,
    TenantId, WorkerId,
};
use trogon_sandbox_protocol::VerbScope;

use crate::constants::{FAKE_MAX_RUNNING, KIND, SILENCE, TENANT};
use crate::host_program::fake;
use crate::support::{Fixture, Granted, TestResult, Worker, completed, verb_request};

/// The lease as the broker would name it, granted or not.
pub(crate) fn granted(worker: &Worker, lease: &str, attempt: &str) -> TestResult<Granted> {
    let target = DispatchTarget {
        worker_id: worker.beat.worker_id.clone(),
        attempt_id: DispatchAttemptId::new(attempt)?,
        epoch: Some(LeaseEpoch::FIRST),
    };
    let lease_id = LeaseId::new(lease);
    Ok(Granted {
        scope: VerbScope {
            tenant: TenantId::new(TENANT)?,
            lease_id: lease_id.clone(),
            worker_id: Some(target.worker_id.clone()),
            attempt_id: Some(target.attempt_id.clone()),
            epoch: target.epoch,
        },
        identity: LeaseAttemptIdentity {
            lease_id,
            provider: KIND,
            target,
        },
    })
}

/// Scopes that differ from the lease's in one part each.
fn strangers(lease: &Granted) -> TestResult<Vec<(&'static str, VerbScope)>> {
    let own = lease.scope.clone();
    Ok(vec![
        (
            "tenant",
            VerbScope {
                tenant: TenantId::new("other")?,
                ..own.clone()
            },
        ),
        (
            "worker",
            VerbScope {
                worker_id: Some(WorkerId::new("other")?),
                ..own.clone()
            },
        ),
        (
            "epoch",
            VerbScope {
                epoch: None,
                ..own.clone()
            },
        ),
        // Last, because the signature check takes the attempt of the latest request for the lease's live one.
        (
            "attempt",
            VerbScope {
                attempt_id: Some(DispatchAttemptId::new("other")?),
                ..own
            },
        ),
    ])
}

#[tokio::test]
async fn only_a_request_signed_for_the_very_assignment_is_answered() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "fenced", json!({})).await?;
    let command = json!({"command": ["print", "secret"]});
    // A body for a lease of the same worker under this lease's signature.
    let (subject, mut body) = verb_request(&lease, "run_command", command.clone());
    if let Some(body) = body.as_object_mut() {
        body.insert("lease_id".into(), "other".into());
    }
    let answer = nats.request::<Value>(&lease.scope, subject, &body, SILENCE).await;
    assert!(answer.is_err(), "{answer:?}");
    assert_eq!(
        completed(nats.run(&lease, &["print", "mine"]).await?)?,
        (0, "mine".into())
    );
    for (part, scope) in strangers(&lease)? {
        let (subject, body) = verb_request(&lease, "run_command", command.clone());
        // The signature check in front of the worker refuses some of these aloud.
        let answer = nats.request::<Value>(&scope, subject, &body, SILENCE).await;
        assert!(
            answer.as_ref().map_or(true, |answer| answer.get("error").is_some()),
            "another {part} got {answer:?}"
        );
        let request = json!({"identity": lease.identity, "intent": "purge"});
        let subject = trogon_sandbox_protocol::subjects::worker_cleanup(KIND, &worker.beat.worker_id);
        let cleaned = nats
            .request::<ProviderCleanupResponse>(&scope, subject, &request, SILENCE)
            .await;
        assert!(
            !matches!(cleaned, Ok(ProviderCleanupResponse::Cleaned { .. })),
            "another {part} ended the lease"
        );
    }
    Ok(())
}

#[tokio::test]
async fn what_a_lease_cannot_have_is_refused_before_a_host_starts() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    for (n, (spec, named)) in [
        (json!({"network_policy": "allow_all"}), "network_policy"),
        (json!({"exposed_ports": [80]}), "exposed_ports"),
        (json!({"privileged": true}), "privileged"),
        (json!({"memory_mib": 1024}), "memory"),
    ]
    .into_iter()
    .enumerate()
    {
        let (refused, _) = nats
            .dispatch(&worker, &format!("lease-{n}"), &format!("attempt-{n}"), spec)
            .await?;
        assert!(
            matches!(&refused, ProviderDispatchReply::LaunchFailed { provider_error } if provider_error.contains(named)),
            "{named}: {refused:?}"
        );
    }
    assert!(nats.lease_folders()?.is_empty() && worker.hosts().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lease_runs_only_so_many_commands_at_once() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "busy", json!({})).await?;
    let detached = json!({"command": ["hang"], "detached": true});
    // Three requests stay free for signals and files.
    let limit = FAKE_MAX_RUNNING as usize - 3;
    let mut ids = Vec::new();
    for _ in 0..limit {
        match nats.verb(&lease, "run_command", detached.clone()).await? {
            RunCommandResponse::Started(started) => ids.push(started.execution_id),
            other => return Err(format!("not started: {other:?}").into()),
        }
    }
    let over: RunCommandResponse = nats.verb(&lease, "run_command", detached).await?;
    assert_eq!(
        over,
        RunCommandResponse::Denied(LeaseError::CommandConcurrencyLimit { limit })
    );

    let id = ids.first().ok_or("no command")?;
    let named = || json!({ "execution_id": id });
    let polled: PollCommandResponse = nats.verb(&lease, "poll_command", named()).await?;
    assert_eq!(polled, PollCommandResponse::Running);
    let stop = json!({"execution_id": id, "grace_seconds": 0});
    let stopped: StopCommandResponse = nats.verb(&lease, "stop_command", stop).await?;
    assert!(matches!(stopped, StopCommandResponse::Stopped { .. }), "{stopped:?}");
    let polled: PollCommandResponse = nats.verb(&lease, "poll_command", named()).await?;
    assert!(
        matches!(&polled, PollCommandResponse::Completed(output) if output.exit_code == 137),
        "{polled:?}"
    );
    let killed: KillCommandResponse = nats.verb(&lease, "kill_command", named()).await?;
    assert_eq!(killed, KillCommandResponse::AlreadyCompleted);
    assert_eq!(completed(nats.run(&lease, &["print", "room"]).await?)?.1, "room");
    Ok(())
}

#[tokio::test]
async fn a_command_that_is_too_long_is_refused_and_never_started() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "long", json!({})).await?;
    for detached in [false, true] {
        let body = json!({"command": ["refuse"], "detached": detached});
        let refused: RunCommandResponse = nats.verb(&lease, "run_command", body).await?;
        assert!(
            matches!(&refused, RunCommandResponse::Denied(LeaseError::InvalidSpec { reason }) if reason.contains("64512 bytes")),
            "{refused:?}"
        );
    }
    Ok(())
}
