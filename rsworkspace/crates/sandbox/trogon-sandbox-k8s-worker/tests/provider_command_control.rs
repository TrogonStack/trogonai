//! Command control on detached executions: kill, stop, restart and the
//! tracked family of survivors a marker scan leaves behind.
//!
//! ```text
//! cargo test -p trogon-sandbox-k8s-worker provider_command_control
//! ```

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::*;
use trogon_sandbox_contract::{
    CommandEnv, KillCommandResponse, LeaseError, LeaseId, OutputRetention, RestartCommandResponse, StdinMode,
    StopCommandResponse, StopSignal, UnixSignal,
};
use trogon_sandbox_k8s_worker::{CommandBuilder, PollOutcome};
use trogon_sandbox_protocol::Provider;

const SOON: Duration = Duration::from_secs(10);

fn command(program: &'static str) -> CommandBuilder {
    Arc::new(move |id| {
        vec![
            "env".into(),
            format!("{}={id}", CommandEnv::RESERVED_KEY),
            program.into(),
        ]
    })
}

async fn finished(world: &World, lease: &LeaseId, execution: &str) -> Boxed<PollOutcome> {
    let outcome = tokio::time::timeout(SOON, async {
        loop {
            match world.provider.poll_command_execution(lease, execution).await {
                Some(PollOutcome::Running) => tokio::time::sleep(Duration::from_millis(10)).await,
                Some(other) => break other,
                None => break PollOutcome::NotFound,
            }
        }
    })
    .await?;
    Ok(outcome)
}

async fn started(
    world: &World,
    lease: &LeaseId,
    program: &'static str,
    stdin: StdinMode,
    retention: OutputRetention,
    timeout: Duration,
) -> Boxed<String> {
    Ok(world
        .provider
        .start_detached_exec_for_lease(lease, command(program), stdin, retention, timeout, 1024)
        .await
        .ok_or("no lease")?)
}

#[tokio::test]
async fn a_held_command_can_be_killed() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-kill");
    let other = lease_id("lease-elsewhere");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.script(ExecScript::new("environ").releases());
    world.cluster.script(ExecScript::new("run-held").hold().exit(137));
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert!(
        world
            .provider
            .kill_command_for_lease(&other, &execution, UnixSignal::Kill)
            .await
            .is_none()
    );
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, "unknown", UnixSignal::Kill)
            .await,
        Some(KillCommandResponse::NotFound)
    );
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
            .await,
        Some(KillCommandResponse::Signaled)
    );
    let PollOutcome::Completed(output) = finished(&world, &lease, &execution).await? else {
        return Err("not completed".into());
    };
    assert_eq!(output.exit_code, 137);
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
            .await,
        Some(KillCommandResponse::AlreadyCompleted)
    );
    Ok(())
}

#[tokio::test]
async fn a_kill_scan_with_survivors_is_denied_not_not_found() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-survivors");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.script(ExecScript::new("environ").stdout(b"42 1234\n"));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;

    let killed = world
        .provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    assert!(
        matches!(killed, Some(KillCommandResponse::Denied(_))),
        "a survivor must be an explicit unconfirmed kill, got {killed:?}"
    );
    let stopped = world
        .provider
        .stop_command_for_lease(&lease, &execution, Duration::ZERO)
        .await;
    assert!(
        matches!(stopped, Some(StopCommandResponse::Denied(_))),
        "a survivor must deny a stop, got {stopped:?}"
    );
    world.cluster.release();
    Ok(())
}

#[tokio::test]
async fn a_kill_reaches_survivors_tracked_by_an_earlier_term() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-tracked");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The TERM scan reports a survivor that stays tracked after the exec ends.
    world.cluster.script(ExecScript::new(" TERM").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new(" KILL").releases());
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Term)
            .await,
        Some(KillCommandResponse::Signaled)
    );
    world.cluster.release();
    let _ = finished(&world, &lease, &execution).await?;
    let kill = world
        .provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    assert_eq!(
        kill,
        Some(KillCommandResponse::Signaled),
        "a later kill must reach the survivor the TERM scan tracked"
    );
    Ok(())
}

#[tokio::test]
async fn a_stop_with_an_unconfirmed_term_escalates_to_sigkill() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-term-unconfirmed");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.script(ExecScript::new(" TERM").exit(3));
    world.cluster.script(ExecScript::new(" KILL").releases());
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::from_millis(100))
            .await,
        Some(StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        })
    );
    Ok(())
}

#[tokio::test]
async fn a_finished_exec_with_a_surviving_descendant_cannot_claim_a_term_stop() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-term-survivor");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The TERM scan confirms delivery and the exec finishes, but the family
    // probe still finds a live descendant, so the stop escalates to SIGKILL.
    world.cluster.script(ExecScript::new(" TERM").releases());
    world.cluster.script(ExecScript::new(" KILL").releases());
    world.cluster.script(ExecScript::new("environ").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new("run-held").exit(0));
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::from_millis(200))
            .await,
        Some(StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        })
    );
    Ok(())
}

#[tokio::test]
async fn a_foreign_lease_cannot_erase_a_tracked_family() -> TestResult {
    let world = World::start().await?;
    let owner = lease_id("lease-family-owner");
    let other = lease_id("lease-family-other");
    world.provider.lease(&lease_request()?, &owner).await?;
    world.provider.lease(&lease_request()?, &other).await?;
    world.cluster.script(ExecScript::new(" TERM").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new(" KILL").releases());
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &owner,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&owner, &execution, UnixSignal::Term)
            .await,
        Some(KillCommandResponse::Signaled)
    );
    world.cluster.release();
    let _ = finished(&world, &owner, &execution).await?;
    // Another lease's kill of the same execution id answers not found and
    // must not forget the survivors the owner's TERM scan tracked.
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&other, &execution, UnixSignal::Kill)
            .await,
        Some(KillCommandResponse::NotFound)
    );
    let kill = world
        .provider
        .kill_command_for_lease(&owner, &execution, UnixSignal::Kill)
        .await;
    assert_eq!(
        kill,
        Some(KillCommandResponse::Signaled),
        "the owning lease's kill must still reach its tracked survivor"
    );
    Ok(())
}

#[tokio::test]
async fn an_unconfirmed_kill_scan_without_survivors_keeps_the_tracked_family() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-kept-family");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The TERM scan tracks a survivor; the kill scan is interrupted (exit 3,
    // no survivor list) and must not forget it.
    world.cluster.script(ExecScript::new(" TERM").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new(" KILL").exit(3));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Term)
            .await,
        Some(KillCommandResponse::Signaled)
    );
    world.cluster.release();
    let _ = finished(&world, &lease, &execution).await?;
    for _ in 0..2 {
        let kill = world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
            .await;
        assert!(
            matches!(kill, Some(KillCommandResponse::Denied(LeaseError::Backend { .. }))),
            "an interrupted kill scan must stay unconfirmed, not already completed: {kill:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_kill_scan_with_tracked_survivors_stays_unconfirmed() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-failed-scan");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The TERM scan tracks a survivor; the kill scan's API call fails, which
    // cannot confirm the survivor gone.
    world.cluster.script(ExecScript::new(" TERM").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new(" KILL").refuse(503));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Term)
            .await,
        Some(KillCommandResponse::Signaled)
    );
    let kill = world
        .provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    assert!(
        matches!(kill, Some(KillCommandResponse::Denied(LeaseError::Backend { .. }))),
        "a failed scan must not claim completion while survivors are tracked: {kill:?}"
    );
    world.cluster.release();
    Ok(())
}

#[tokio::test]
async fn a_survivor_that_leaves_before_its_kill_reports_already_completed() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-vanished-survivor");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The exec finishes before the stop, the family probe finds a survivor,
    // and the kill scan finds nothing left: no TERM was ever delivered, so
    // the stop answers already completed instead of claiming SIGTERM.
    world.cluster.script(ExecScript::new(" KILL").exit(1));
    world.cluster.script(ExecScript::new("environ").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new("run-held").exit(0));
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    let _ = finished(&world, &lease, &execution).await?;
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::ZERO)
            .await,
        Some(StopCommandResponse::AlreadyCompleted)
    );
    Ok(())
}

#[tokio::test]
async fn a_deadline_kill_starts_from_survivors_an_earlier_term_tracked() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-deadline-tracked");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The TERM kill tracks a survivor; the deadline kill scan is refused only
    // when it is handed that identity, so the scan must carry it.
    world.cluster.script(ExecScript::new(" TERM").stdout(b"42 1234"));
    world.cluster.script(ExecScript::new("42:1234").refuse(503));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        Duration::from_millis(2000),
    )
    .await?;
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Term)
            .await,
        Some(KillCommandResponse::Signaled)
    );
    assert!(
        matches!(finished(&world, &lease, &execution).await?, PollOutcome::Failed(_)),
        "a deadline kill that cannot reach the tracked survivor must stay uncertain"
    );
    let kill_scans: Vec<String> = world
        .cluster
        .state()
        .execs
        .iter()
        .filter(|command| command.contains(" KILL"))
        .cloned()
        .collect();
    assert!(
        kill_scans.iter().any(|command| command.contains("42:1234")),
        "the deadline kill scan must carry the tracked identity: {kill_scans:?}"
    );
    world.cluster.release();
    Ok(())
}

#[tokio::test]
async fn a_signal_without_a_marker_is_retried_until_the_command_ends() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-retry");
    world.provider.lease(&lease_request()?, &lease).await?;
    // The marker scan fails while the command is held, then the command ends on its own.
    world.cluster.script(ExecScript::new("environ").refuse(503));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    let release = tokio::spawn({
        let provider = world.provider.clone();
        let lease = lease.clone();
        let execution = execution.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            provider
                .kill_command_for_lease(&lease, &execution, UnixSignal::Term)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    world.cluster.release();
    assert_eq!(release.await?, Some(KillCommandResponse::AlreadyCompleted));

    // A command that never shows its marker is reported as not found after the wait.
    world.cluster.state().scripts.clear();
    world.cluster.script(ExecScript::new("environ").refuse(503));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
            .await,
        Some(KillCommandResponse::NotFound)
    );
    world.cluster.release();
    Ok(())
}

#[tokio::test]
async fn stop_ends_commands_gracefully_or_by_force() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-stop");
    let other = lease_id("lease-elsewhere");
    world.provider.lease(&lease_request()?, &lease).await?;
    assert!(
        world
            .provider
            .stop_command_for_lease(&other, "x", Duration::ZERO)
            .await
            .is_none()
    );
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, "unknown", Duration::ZERO)
            .await,
        Some(StopCommandResponse::NotFound)
    );

    // The terminate signal ends it within the grace.
    world.cluster.script(ExecScript::new("environ").releases());
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::from_secs(5))
            .await,
        Some(StopCommandResponse::Stopped {
            signal: StopSignal::Term
        })
    );
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::ZERO)
            .await,
        Some(StopCommandResponse::AlreadyCompleted)
    );

    // It ignores the terminate signal, so the kill follows.
    let lease = lease_id("lease-force");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.state().scripts.clear();
    world.cluster.script(ExecScript::new(" KILL").releases());
    world.cluster.script(ExecScript::new("environ"));
    world.cluster.script(ExecScript::new("run-stubborn").hold());
    let execution = started(
        &world,
        &lease,
        "run-stubborn",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::from_millis(100))
            .await,
        Some(StopCommandResponse::Stopped {
            signal: StopSignal::Kill
        })
    );
    Ok(())
}

#[tokio::test]
async fn restart_runs_a_command_again_under_a_new_id() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-restart");
    assert!(
        world
            .provider
            .restart_command_for_lease(&lease, "x", Duration::ZERO)
            .await
            .is_none()
    );
    world.provider.lease(&lease_request()?, &lease).await?;
    assert_eq!(
        world
            .provider
            .restart_command_for_lease(&lease, "unknown", Duration::ZERO)
            .await,
        Some(RestartCommandResponse::NotFound)
    );
    world.cluster.script(ExecScript::new("run-again").stdout(b"again"));
    let execution = started(
        &world,
        &lease,
        "run-again",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    finished(&world, &lease, &execution).await?;
    let Some(RestartCommandResponse::Restarted { execution_id }) = world
        .provider
        .restart_command_for_lease(&lease, &execution, Duration::from_secs(1))
        .await
    else {
        return Err("not restarted".into());
    };
    assert_ne!(execution_id.as_str(), execution);
    assert!(matches!(
        finished(&world, &lease, execution_id.as_str()).await?,
        PollOutcome::Completed(_)
    ));
    Ok(())
}

#[tokio::test]
async fn a_detached_command_past_its_timeout_is_killed_or_reported_uncertain() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-timeout");
    world.provider.lease(&lease_request()?, &lease).await?;
    let short = Duration::from_millis(200);

    for retention in [OutputRetention::Buffer, OutputRetention::StreamOnly] {
        // The kill reaches the command, which ends and reports the timeout.
        world.cluster.state().scripts.clear();
        world.cluster.script(ExecScript::new("environ").releases());
        world.cluster.script(ExecScript::new("run-held").hold());
        let killed = started(&world, &lease, "run-held", StdinMode::Closed, retention, short).await?;
        let PollOutcome::Completed(output) = finished(&world, &lease, &killed).await? else {
            return Err("a killed command must complete".into());
        };
        assert!(output.timed_out);

        // The kill cannot be confirmed, so the outcome is unknown until the command ends.
        world.cluster.state().scripts.clear();
        world.cluster.script(ExecScript::new("environ").refuse(503));
        world.cluster.script(ExecScript::new("run-held").hold());
        let lost = started(&world, &lease, "run-held", StdinMode::Closed, retention, short).await?;
        assert!(matches!(finished(&world, &lease, &lost).await?, PollOutcome::Failed(_)));
        world.cluster.release();
    }
    Ok(())
}

#[tokio::test]
async fn a_command_that_survives_every_signal_is_denied_a_stop_or_restart() -> TestResult {
    let world = World::start().await?;
    let stop_lease = lease_id("lease-stubborn-stop");
    let restart_lease = lease_id("lease-stubborn-restart");
    world.provider.lease(&lease_request()?, &stop_lease).await?;
    world.provider.lease(&lease_request()?, &restart_lease).await?;
    // The signals are delivered, yet the command keeps running.
    world.cluster.script(ExecScript::new("environ"));
    world.cluster.script(ExecScript::new("run-stubborn").hold());
    let grace = Duration::from_millis(50);
    let to_stop = started(
        &world,
        &stop_lease,
        "run-stubborn",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    let to_restart = started(
        &world,
        &restart_lease,
        "run-stubborn",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;

    let (stopped, restarted) = tokio::join!(
        world.provider.stop_command_for_lease(&stop_lease, &to_stop, grace),
        world
            .provider
            .restart_command_for_lease(&restart_lease, &to_restart, grace),
    );
    assert!(matches!(stopped, Some(StopCommandResponse::Denied(_))), "{stopped:?}");
    assert!(
        matches!(restarted, Some(RestartCommandResponse::Denied(_))),
        "{restarted:?}"
    );
    world.cluster.release();
    Ok(())
}

#[tokio::test]
async fn a_command_whose_marker_never_shows_cannot_be_stopped_or_restarted() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-unmarked");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.script(ExecScript::new("environ").refuse(503));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert_eq!(
        world
            .provider
            .stop_command_for_lease(&lease, &execution, Duration::ZERO)
            .await,
        Some(StopCommandResponse::NotFound)
    );
    assert_eq!(
        world
            .provider
            .restart_command_for_lease(&lease, &execution, Duration::ZERO)
            .await,
        Some(RestartCommandResponse::NotFound)
    );
    world.cluster.release();
    Ok(())
}

#[tokio::test]
async fn a_lease_cancelled_while_a_signal_waits_for_its_marker_finds_nothing() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-vanishing");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.script(ExecScript::new("environ").refuse(503));
    world.cluster.script(ExecScript::new("run-held").hold());
    let execution = started(
        &world,
        &lease,
        "run-held",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    let signalled = tokio::spawn({
        let provider = world.provider.clone();
        let lease = lease.clone();
        async move {
            provider
                .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    world.provider.cancel(&lease).await?;
    assert_eq!(signalled.await?, Some(KillCommandResponse::NotFound));
    world.cluster.release();
    Ok(())
}
