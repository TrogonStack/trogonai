mod support;

use std::sync::Arc;
use std::time::Duration;

use support::*;
use trogon_sandbox_contract::{
    CommandEnv, LeaseId, OutputRetention, StdinChunk, StdinEof, StdinMode, StdinSeq, WriteStdinResponse,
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
async fn bounded_commands_return_their_output_or_time_out() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-bounded");
    let build = |id: &str| {
        vec![
            "env".to_string(),
            format!("{}={id}", CommandEnv::RESERVED_KEY),
            "run-bounded".to_string(),
        ]
    };
    assert!(
        world
            .provider
            .exec_in_pod_for_lease(&lease, vec!["true".into()])
            .await
            .is_none()
    );
    assert!(
        world
            .provider
            .exec_bounded_for_lease(&lease, build, SOON, 1024)
            .await
            .is_none()
    );
    assert!(
        world
            .provider
            .exec_in_pod_with_stdin_for_lease(&lease, vec!["cat".into()], b"x".to_vec())
            .await
            .is_none()
    );
    world.provider.lease(&lease_request()?, &lease).await?;

    world
        .cluster
        .script(ExecScript::new("run-bounded").stdout(b"hello").stderr(b"warn").exit(3));
    let output = world
        .provider
        .exec_bounded_for_lease(&lease, build, SOON, 1024)
        .await
        .ok_or("no lease")??;
    assert_eq!(
        (output.exit_code, output.stdout.as_slice(), output.stderr.as_slice()),
        (3, &b"hello"[..], &b"warn"[..])
    );

    let plain = world
        .provider
        .exec_in_pod_for_lease(&lease, vec!["run-bounded".into()])
        .await
        .ok_or("no lease")??;
    assert_eq!(plain.stdout, b"hello");
    let fed = world
        .provider
        .exec_in_pod_with_stdin_for_lease(&lease, vec!["run-bounded".into()], b"input".to_vec())
        .await
        .ok_or("no lease")??;
    assert_eq!(fed.exit_code, 3);
    assert!(world.cluster.stdin_is(b"input").await);

    world.cluster.state().scripts.clear();
    world.cluster.script(ExecScript::new("environ").releases());
    world.cluster.script(ExecScript::new("run-bounded").hold());
    let timed = world
        .provider
        .exec_bounded_for_lease(&lease, build, Duration::from_millis(200), 1024)
        .await
        .ok_or("no lease")??;
    assert!(timed.timed_out);
    Ok(())
}

#[tokio::test]
async fn detached_commands_complete_and_stay_pollable() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-detached");
    let other = lease_id("lease-other");
    world.provider.lease(&lease_request()?, &lease).await?;
    world.cluster.script(ExecScript::new("run-done").stdout(b"finished"));
    let execution = started(
        &world,
        &lease,
        "run-done",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    let PollOutcome::Completed(output) = finished(&world, &lease, &execution).await? else {
        return Err("not completed".into());
    };
    assert_eq!(output.stdout, b"finished");
    assert!(matches!(
        world.provider.poll_command_execution(&lease, &execution).await,
        Some(PollOutcome::Completed(_))
    ));
    assert!(matches!(
        world.provider.poll_command_execution(&lease, "unknown").await,
        Some(PollOutcome::NotFound)
    ));
    assert!(
        world
            .provider
            .poll_command_execution(&other, &execution)
            .await
            .is_none()
    );

    // An attached exec: streamed output, closed stdin.
    let streamed = started(
        &world,
        &lease,
        "run-done",
        StdinMode::Closed,
        OutputRetention::StreamOnly,
        SOON,
    )
    .await?;
    assert!(matches!(
        finished(&world, &lease, &streamed).await?,
        PollOutcome::Completed(_)
    ));

    // A cluster that refuses exec fails the execution.
    world.cluster.state().scripts.clear();
    world.cluster.script(ExecScript::new("").refuse(503));
    let refused = started(
        &world,
        &lease,
        "run-refused",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    assert!(matches!(
        finished(&world, &lease, &refused).await?,
        PollOutcome::Failed(_)
    ));
    let refused = started(
        &world,
        &lease,
        "run-refused",
        StdinMode::Closed,
        OutputRetention::StreamOnly,
        SOON,
    )
    .await?;
    assert!(matches!(
        finished(&world, &lease, &refused).await?,
        PollOutcome::Failed(_)
    ));
    assert!(
        world
            .provider
            .start_detached_exec_for_lease(
                &other,
                command("x"),
                StdinMode::Closed,
                OutputRetention::Buffer,
                SOON,
                1024
            )
            .await
            .is_none()
    );
    world.provider.cancel(&lease).await?;
    assert!(
        world
            .provider
            .poll_command_execution(&lease, &execution)
            .await
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn interactive_commands_take_stdin_in_order() -> TestResult {
    let world = World::start().await?;
    let lease = lease_id("lease-stdin");
    let other = lease_id("lease-elsewhere");
    let chunk = |bytes: &[u8]| StdinChunk::new(bytes.to_vec());
    assert!(
        world
            .provider
            .write_stdin_for_lease(&other, "x", StdinSeq::new(0), chunk(b"a")?, StdinEof::Keep)
            .await
            .is_none()
    );
    world.provider.lease(&lease_request()?, &lease).await?;
    world
        .cluster
        .script(ExecScript::new("run-cat").until_stdin_closes().stdout(b"echoed"));
    let execution = started(
        &world,
        &lease,
        "run-cat",
        StdinMode::Interactive,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;

    let first = world
        .provider
        .write_stdin_for_lease(&lease, &execution, StdinSeq::new(0), chunk(b"one ")?, StdinEof::Keep)
        .await;
    assert!(matches!(first, Some(WriteStdinResponse::Written { .. })), "{first:?}");
    let second = world
        .provider
        .write_stdin_for_lease(&lease, &execution, StdinSeq::new(1), chunk(b"two")?, StdinEof::Close)
        .await;
    assert!(matches!(second, Some(WriteStdinResponse::Written { .. })), "{second:?}");
    let PollOutcome::Completed(output) = finished(&world, &lease, &execution).await? else {
        return Err("not completed".into());
    };
    assert_eq!(output.stdout, b"echoed");
    assert!(world.cluster.stdin_is(b"one two").await);
    let late = world
        .provider
        .write_stdin_for_lease(&lease, &execution, StdinSeq::new(2), chunk(b"x")?, StdinEof::Keep)
        .await;
    assert!(matches!(late, Some(WriteStdinResponse::AlreadyCompleted)), "{late:?}");
    let unknown = world
        .provider
        .write_stdin_for_lease(&lease, "unknown", StdinSeq::new(0), chunk(b"x")?, StdinEof::Keep)
        .await;
    assert!(matches!(unknown, Some(WriteStdinResponse::NotFound)));
    let closed = started(
        &world,
        &lease,
        "run-done",
        StdinMode::Closed,
        OutputRetention::Buffer,
        SOON,
    )
    .await?;
    let not_interactive = world
        .provider
        .write_stdin_for_lease(&lease, &closed, StdinSeq::new(0), chunk(b"x")?, StdinEof::Keep)
        .await;
    assert!(matches!(
        not_interactive,
        Some(WriteStdinResponse::StdinNotInteractive | WriteStdinResponse::AlreadyCompleted)
    ));
    Ok(())
}
