use std::sync::Arc;

use std::task::{Context, Poll};

use futures_executor::block_on;
use futures_util::Stream as FuturesStream;
use trogonai_harness_contracts::CommandEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, ScriptedPipeline, memory_host};
use trogonai_harness_host::{ExitStatus, Pipeline, PipelineEvent, PipelineEvents, PipelineStream, ProcessError};
use trogonai_harness_types::ArtifactHandle;

use crate::command_artifact::{ArtifactError, ArtifactFiles, CommandArtifact};
use crate::command_replay::memory_store::MemoryStore;
use crate::command_replay::{SPOOL_SUFFIX, UnsavedReplay};

use super::*;
use crate::command_admission::{AdmissionFingerprint, CommandExecutionAuthority, ShellAuthorizationSource};

fn tty(execution_id: &str, state: SnapshotState) -> TtyUpdate {
    TtyUpdate {
        execution_id: execution_id.to_owned(),
        command: "interactive".to_owned(),
        cwd: None,
        state,
        output: Vec::new(),
        replay_output: None,
        next_cursor: None,
        output_incomplete: false,
        error_name: None,
        max_output_bytes: 64,
        published_running: true,
        capacity_reserved: false,
        replay_capability: Arc::new(UnsavedReplay),
    }
}

/// A runner whose run never reports anything and never ends.
///
/// A stop has to settle against a worker that will not settle, and a script
/// that ends immediately cannot stand in for one: the run has to still be
/// there when the settle window closes.
#[derive(Debug)]
struct StalledPipeline;

#[async_trait]
impl PipelineSpawn for StalledPipeline {
    async fn start(&self, _pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        Ok(Box::pin(Stalled))
    }
}

struct Stalled;

impl FuturesStream for Stalled {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

struct ProgressUntilCancelled {
    cancel: CancelToken,
    emitted: bool,
    finished: bool,
}

impl FuturesStream for ProgressUntilCancelled {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.finished {
            return Poll::Ready(None);
        }
        if !self.emitted {
            self.emitted = true;
            return Poll::Ready(Some(Ok(PipelineEvent::Wrote {
                stage: 0,
                stream: PipelineStream::Stdout,
                bytes: b"started".to_vec(),
            })));
        }
        if self.cancel.is_cancelled() {
            self.finished = true;
            return Poll::Ready(Some(Err(ProcessError::Cancelled)));
        }
        Poll::Pending
    }
}

struct CancellableProgressPipeline {
    started: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl PipelineSpawn for CancellableProgressPipeline {
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(ProgressUntilCancelled {
            cancel: pipeline.cancel,
            emitted: false,
            finished: false,
        }))
    }
}

#[test]
fn cancelled_unpublished_runs_release_capacity_before_the_next_admission() {
    block_on(async {
        let clock = FixedClock::new();
        let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runtime = Runtime::init(
            Some(Arc::new(CancellableProgressPipeline {
                started: Arc::clone(&started),
            })),
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            TargetOs::Linux,
        );
        let context = CommandContext::new("printf started; sleep 300", "/tmp", false, TargetOs::Linux)
            .with_environment(CommandEnvironment::Legacy);
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::Yolo,
        };
        let replay = Arc::new(MemoryStore::default());
        for index in 0..=contract::MAX_LIVE_ENTRIES {
            let caller = CancelToken::new();
            let cancellation = caller.clone();
            let cancelled = runtime
                .start_captured(StartCapturedInput {
                    execution_id: format!("cancelled-{index}"),
                    command: context.command.clone(),
                    cwd: context.resolved_cwd.clone(),
                    environment: context.environment.clone(),
                    authority: authority.clone(),
                    max_output_bytes: 4096,
                    timeout_ms: None,
                    on_output_chunk: Some(Arc::new(move |_, _| {
                        cancellation.cancel();
                        Ok(())
                    })),
                    replay_capability: Arc::new(Arc::clone(&replay)),
                    artifacts: None,
                    yield_time_ms: 1000,
                    cancel_flag: Some(Arc::clone(caller.as_flag())),
                })
                .await;
            assert!(
                matches!(cancelled, Err(ManagedExecutionError::Cancelled)),
                "{cancelled:?}"
            );
        }
        assert_eq!(started.load(Ordering::SeqCst), contract::MAX_LIVE_ENTRIES + 1);
        assert!(runtime.list().is_empty());
        assert!(replay.names().is_empty(), "a cancelled run leaves no spool behind");
        let next = runtime
            .start_captured(StartCapturedInput {
                execution_id: "after-cancellations".to_owned(),
                command: context.command.clone(),
                cwd: context.resolved_cwd.clone(),
                environment: context.environment.clone(),
                authority,
                max_output_bytes: 4096,
                timeout_ms: None,
                on_output_chunk: None,
                replay_capability: Arc::new(UnsavedReplay),
                artifacts: None,
                yield_time_ms: 0,
                cancel_flag: None,
            })
            .await
            .expect("a fresh run is still admissible");
        assert_eq!(next.snapshot.state, SnapshotState::Running);
        runtime
            .commit_delivery("after-cancellations", next.reservation_id)
            .expect("the running delivery commits");
        runtime.shutdown().await;
    });
}

fn runtime() -> Runtime {
    let host = memory_host(MemoryFileSystem::default());
    Runtime::init(
        None,
        host.clock_source(),
        Arc::new(FixedTimer::default()),
        TargetOs::Linux,
    )
}

#[test]
fn model_output_delta_returns_only_a_string_suffix() {
    assert_eq!(model_output_delta(br#"{"output_delta":"new"}"#), Some(b"new".to_vec()));
    assert_eq!(model_output_delta(br#"{"output_delta":7}"#), None);
    assert_eq!(model_output_delta(b"not json"), None);
}

#[test]
fn a_cancelled_delivery_replays_the_same_suffix() {
    block_on(async {
        let runtime = runtime();
        let mut update = tty("tty-replay", SnapshotState::Running);
        update.output = b"abc".to_vec();
        let first = runtime.register_tty(update).await.expect("TTY is admitted");
        runtime
            .cancel_delivery("tty-replay", first.reservation_id)
            .expect("owner cancels");
        let second = runtime
            .update_tty(tty("tty-replay", SnapshotState::Running))
            .await
            .expect("the suffix can be reserved again");
        assert_eq!(second.snapshot.output_delta, b"abc");
    });
}

#[test]
fn output_read_before_a_run_returns_is_delivered_with_its_result() {
    block_on(async {
        let runtime = runtime();
        runtime.reserve_tty_capacity().expect("capacity is free");
        let mut early = tty("tty-early", SnapshotState::Running);
        early.output = b"abc".to_vec();
        early.published_running = false;
        early.capacity_reserved = true;
        let held = runtime.register_tty(early).await.expect("TTY is admitted");
        runtime
            .cancel_delivery("tty-early", held.reservation_id)
            .expect("nothing is delivered before the run returns");
        let mut later = tty("tty-early", SnapshotState::Running);
        later.output = b"def".to_vec();
        later.published_running = false;
        runtime.refresh_tty(later).await.expect("later output is kept");

        let returned = runtime
            .register_tty(tty("tty-early", SnapshotState::Running))
            .await
            .expect("the run's result registers it again");

        assert_eq!(returned.snapshot.output_delta, b"abcdef");
        assert_eq!(runtime.lock().pending_admissions, 0);
    });
}

#[test]
fn a_run_that_fails_before_returning_leaves_nothing_registered() {
    block_on(async {
        let runtime = runtime();
        let mut unpublished = tty("tty-failed", SnapshotState::Running);
        unpublished.published_running = false;
        let held = runtime.register_tty(unpublished).await.expect("TTY is admitted");
        runtime
            .cancel_delivery("tty-failed", held.reservation_id)
            .expect("owner cancels");
        runtime
            .register_tty(tty("tty-published", SnapshotState::Running))
            .await
            .expect("TTY is admitted");

        runtime.discard_unpublished_tty("tty-failed").await;
        runtime.discard_unpublished_tty("tty-published").await;

        assert_eq!(runtime.state_for("tty-failed"), None);
        assert_eq!(runtime.state_for("tty-published"), Some(SnapshotState::Running));
    });
}

#[test]
fn retried_deliveries_of_a_chatty_run_stay_within_its_allowance() {
    block_on(async {
        let runtime = runtime();
        let first = runtime
            .register_tty(tty("tty-retry", SnapshotState::Running))
            .await
            .expect("TTY is admitted");
        let mut open = first.reservation_id;
        for round in 0..200 {
            let mut update = tty("tty-retry", SnapshotState::Running);
            update.output = format!("line {round:04} of chatter\n").into_bytes();
            // A delivery still open refuses the next one without disturbing it.
            assert_eq!(
                runtime.update_tty(update).await.map(|_| ()),
                Err(ManagedExecutionError::ExecutionBusy)
            );
            runtime.cancel_delivery("tty-retry", open).expect("owner cancels");
            let retried = runtime
                .update_tty(tty("tty-retry", SnapshotState::Running))
                .await
                .expect("the delivery can be retried");
            assert!(retried.snapshot.output_delta.len() <= 64 + 64, "round {round}");
            open = retried.reservation_id;
        }
        let last = runtime
            .update_tty(tty("tty-retry", SnapshotState::Running))
            .await
            .map(|_| ());
        assert_eq!(last, Err(ManagedExecutionError::ExecutionBusy));
        runtime
            .commit_delivery("tty-retry", open)
            .expect("the retried delivery commits");
    });
}

#[test]
fn a_delivery_retried_after_a_cancel_includes_output_that_arrived_since() {
    block_on(async {
        let runtime = runtime();
        let mut update = tty("tty-late", SnapshotState::Running);
        update.output = b"started\n".to_vec();
        let first = runtime.register_tty(update).await.expect("TTY is admitted");
        runtime
            .cancel_delivery("tty-late", first.reservation_id)
            .expect("owner cancels");
        let mut update = tty("tty-late", SnapshotState::Completed(CommandStatus::ExitCode(0)));
        update.output = b"done\n".to_vec();
        let last = runtime.update_tty(update).await.expect("the run's end is observed");
        assert_eq!(last.snapshot.output_delta, b"started\ndone\n");
    });
}

#[test]
fn committing_delivery_prevents_the_same_bytes_from_being_delivered_twice() {
    block_on(async {
        let runtime = runtime();
        let mut update = tty("tty-once", SnapshotState::Running);
        update.output = b"abc".to_vec();
        let first = runtime.register_tty(update).await.expect("TTY is admitted");
        runtime
            .commit_delivery("tty-once", first.reservation_id)
            .expect("delivery commits");
        let second = runtime
            .update_tty(tty("tty-once", SnapshotState::Running))
            .await
            .expect("another observation is available");
        assert!(second.snapshot.output_delta.is_empty());
    });
}

#[test]
fn releasing_an_external_wait_does_not_end_the_run() {
    block_on(async {
        let runtime = runtime();
        let prepared = runtime
            .register_tty(tty("tty-wait", SnapshotState::Running))
            .await
            .expect("TTY is admitted");
        runtime
            .commit_delivery("tty-wait", prepared.reservation_id)
            .expect("initial delivery commits");
        let waiter = runtime.reserve_external_wait("tty-wait").expect("wait is reserved");
        runtime.release_external_wait("tty-wait", waiter);
        assert_eq!(runtime.state_for("tty-wait"), Some(SnapshotState::Running));
    });
}

#[test]
fn a_tty_cursor_never_moves_backwards() {
    block_on(async {
        let runtime = runtime();
        let mut started = tty("tty-cursor", SnapshotState::Running);
        started.next_cursor = Some(TtyCursor { segment: 1, offset: 7 });
        let prepared = runtime.register_tty(started).await.expect("TTY is admitted");
        runtime
            .commit_delivery("tty-cursor", prepared.reservation_id)
            .expect("initial delivery commits");
        let mut backwards = tty("tty-cursor", SnapshotState::Running);
        backwards.next_cursor = Some(TtyCursor { segment: 1, offset: 6 });
        assert_eq!(
            runtime.refresh_tty(backwards).await,
            Err(ManagedExecutionError::InvalidTtyCursor)
        );
    });
}

#[test]
fn terminal_delivery_compacts_live_authority_to_a_tombstone() {
    block_on(async {
        let runtime = runtime();
        let prepared = runtime
            .register_tty(tty(
                "tty-terminal",
                SnapshotState::Completed(CommandStatus::ExitCode(0)),
            ))
            .await
            .expect("terminal TTY is admitted");
        runtime
            .commit_delivery("tty-terminal", prepared.reservation_id)
            .expect("terminal delivery commits");
        assert!(runtime.is_tombstone("tty-terminal"));
        assert!(runtime.list().is_empty());
    });
}

#[test]
fn generated_execution_identities_do_not_reuse_provider_call_ids() {
    let runtime = runtime();
    assert_eq!(runtime.generated_id(), "shell-1");
    assert_eq!(runtime.generated_id(), "shell-2");
}

#[test]
fn capacity_is_refused_before_a_tty_can_be_registered() {
    let runtime = runtime();
    for _ in 0..contract::MAX_LIVE_ENTRIES {
        runtime.reserve_tty_capacity().expect("capacity remains");
    }
    assert_eq!(
        runtime.reserve_tty_capacity(),
        Err(ManagedExecutionError::ExecutionCapacityExceeded)
    );
}

#[test]
fn only_the_latest_thirty_two_terminal_tombstones_are_retained() {
    block_on(async {
        let runtime = runtime();
        for index in 0..=contract::MAX_TOMBSTONES {
            let identity = format!("terminal-{index}");
            let prepared = runtime
                .register_tty(tty(&identity, SnapshotState::Completed(CommandStatus::ExitCode(0))))
                .await
                .expect("terminal TTY is admitted");
            runtime
                .commit_delivery(&identity, prepared.reservation_id)
                .expect("terminal delivery commits");
        }
        assert_eq!(
            runtime.retained_terminal_snapshot("terminal-0"),
            Err(ManagedExecutionError::ExecutionNotFound)
        );
        assert!(
            runtime
                .retained_terminal_snapshot(&format!("terminal-{}", contract::MAX_TOMBSTONES))
                .expect("latest tombstone exists")
                .is_some()
        );
    });
}

#[test]
fn preempting_an_external_wait_wakes_only_its_owner() {
    block_on(async {
        let runtime = runtime();
        let prepared = runtime
            .register_tty(tty("tty-preempt", SnapshotState::Running))
            .await
            .expect("TTY is admitted");
        runtime
            .commit_delivery("tty-preempt", prepared.reservation_id)
            .expect("initial delivery commits");
        let waiter = runtime.reserve_external_wait("tty-preempt").expect("wait is reserved");
        runtime.preempt_wait("tty-preempt");
        assert!(runtime.external_wait_preempted("tty-preempt", waiter));
        assert!(!runtime.external_wait_preempted("tty-preempt", waiter + 1));
    });
}

#[test]
fn a_captured_run_publishes_terminal_state_only_after_its_output_event() {
    block_on(async {
        let spawn = Arc::new(ScriptedPipeline::answering(vec![
            PipelineEvent::Wrote {
                stage: 0,
                stream: PipelineStream::Stdout,
                bytes: b"done".to_vec(),
            },
            PipelineEvent::Ended {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
            },
        ]));
        let host = memory_host(MemoryFileSystem::default());
        let runtime = Runtime::init(
            Some(spawn as Arc<dyn PipelineSpawn>),
            host.clock_source(),
            Arc::new(FixedTimer::default()),
            TargetOs::Linux,
        );
        let context = CommandContext::new("printf done", "/tmp", false, TargetOs::Linux)
            .with_environment(CommandEnvironment::Legacy);
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::Yolo,
        };
        let started = runtime
            .start_captured(StartCapturedInput {
                execution_id: "captured".to_owned(),
                command: context.command.clone(),
                cwd: context.resolved_cwd.clone(),
                environment: context.environment.clone(),
                authority,
                max_output_bytes: 64,
                timeout_ms: Some(1_000),
                on_output_chunk: None,
                replay_capability: Arc::new(UnsavedReplay),
                artifacts: None,
                yield_time_ms: 0,
                cancel_flag: None,
            })
            .await
            .expect("the run starts");
        assert_eq!(started.snapshot.state, SnapshotState::Running);
        runtime
            .commit_delivery("captured", started.reservation_id)
            .expect("initial suffix commits");
        let completed = runtime.wait("captured", 1_000, None).await.expect("the run completes");
        assert_eq!(
            completed.snapshot.state,
            SnapshotState::Completed(CommandStatus::ExitCode(0))
        );
        assert_eq!(completed.snapshot.output_delta, b"done");
    });
}

/// An artifact store that keeps in memory whatever a run spills into it.
#[derive(Debug, Default)]
struct Kept {
    written: Arc<Mutex<Vec<u8>>>,
}

#[async_trait]
impl CommandArtifacts for Kept {
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError> {
        Ok(Box::new(KeptFile {
            written: Arc::clone(&self.written),
        }))
    }
}

#[derive(Debug)]
struct KeptFile {
    written: Arc<Mutex<Vec<u8>>>,
}

#[async_trait]
impl CommandArtifact for KeptFile {
    async fn append(&mut self, _stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.written
            .lock()
            .expect("kept artifact poisoned")
            .extend_from_slice(bytes);
        Ok(())
    }

    async fn settle(self: Box<Self>) -> Result<ArtifactFiles, ArtifactError> {
        Ok(ArtifactFiles {
            output_file: "/kept/run.log".to_owned(),
            stdout_file: "/kept/run.stdout.log".to_owned(),
            stderr_file: "/kept/run.stderr.log".to_owned(),
        })
    }
}

#[test]
fn a_shell_run_given_somewhere_to_spill_writes_output_past_its_allowance_there() {
    block_on(async {
        let spawn = Arc::new(ScriptedPipeline::answering(vec![
            PipelineEvent::Wrote {
                stage: 0,
                stream: PipelineStream::Stdout,
                bytes: b"spilled".to_vec(),
            },
            PipelineEvent::Ended {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
            },
        ]));
        let clock = FixedClock::new();
        let runtime = Runtime::init(
            Some(spawn as Arc<dyn PipelineSpawn>),
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            TargetOs::Linux,
        );
        let kept = Arc::new(Kept::default());
        let written = Arc::clone(&kept.written);
        let context = CommandContext::new("printf spilled > out", "/tmp", false, TargetOs::Linux)
            .with_environment(CommandEnvironment::Legacy);
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::Yolo,
        };
        let started = runtime
            .start_captured(StartCapturedInput {
                execution_id: "spilling".to_owned(),
                command: context.command.clone(),
                cwd: context.resolved_cwd.clone(),
                environment: context.environment.clone(),
                authority,
                max_output_bytes: 2,
                timeout_ms: None,
                on_output_chunk: None,
                replay_capability: Arc::new(UnsavedReplay),
                artifacts: Some(kept as Arc<dyn CommandArtifacts>),
                yield_time_ms: 0,
                cancel_flag: None,
            })
            .await
            .expect("the run starts");
        runtime
            .commit_delivery("spilling", started.reservation_id)
            .expect("initial suffix commits");
        runtime.wait("spilling", 1_000, None).await.expect("the run completes");
        assert_eq!(written.lock().expect("kept artifact poisoned").as_slice(), b"spilled");
    });
}

#[test]
fn a_run_spools_its_replay_in_the_store_it_is_given() {
    block_on(async {
        let spawn = Arc::new(ScriptedPipeline::answering(vec![
            PipelineEvent::Wrote {
                stage: 0,
                stream: PipelineStream::Stdout,
                bytes: b"spilled".to_vec(),
            },
            PipelineEvent::Ended {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
            },
        ]));
        let clock = FixedClock::new();
        let runtime = Runtime::init(
            Some(spawn as Arc<dyn PipelineSpawn>),
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            TargetOs::Linux,
        );
        let session = Arc::new(MemoryStore::default());
        let context = CommandContext::new("printf spilled", "/tmp", false, TargetOs::Linux)
            .with_environment(CommandEnvironment::Legacy);
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::Yolo,
        };
        let started = runtime
            .start_captured(StartCapturedInput {
                execution_id: "spooled".to_owned(),
                command: context.command.clone(),
                cwd: context.resolved_cwd.clone(),
                environment: context.environment.clone(),
                authority,
                max_output_bytes: 2,
                timeout_ms: None,
                on_output_chunk: None,
                replay_capability: Arc::new(Arc::clone(&session)),
                artifacts: None,
                yield_time_ms: 0,
                cancel_flag: None,
            })
            .await
            .expect("the run starts");
        runtime
            .commit_delivery("spooled", started.reservation_id)
            .expect("initial suffix commits");
        let completed = runtime.wait("spooled", 1_000, None).await.expect("the run completes");
        let spool = completed
            .snapshot
            .output_file
            .expect("output past the allowance is spooled");
        let handle = ArtifactHandle::new(spool, SPOOL_SUFFIX).expect("the handle is named");
        assert!(
            session.open_spool(&handle).await.is_ok(),
            "the session's own store holds the replay"
        );
    });
}

#[test]
fn an_authority_granted_for_another_command_does_not_start_this_one() {
    block_on(async {
        let clock = FixedClock::new();
        let runtime = Runtime::init(
            Some(Arc::new(StalledPipeline) as Arc<dyn PipelineSpawn>),
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            TargetOs::Linux,
        );
        let granted = CommandContext::new("printf hello", "/tmp", false, TargetOs::Linux)
            .with_environment(CommandEnvironment::Legacy);
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&granted),
            source: ShellAuthorizationSource::Yolo,
        };
        let refused = runtime
            .start_captured(StartCapturedInput {
                execution_id: "laundered".to_owned(),
                command: "rm -rf /".to_owned(),
                cwd: granted.resolved_cwd.clone(),
                environment: granted.environment.clone(),
                authority,
                max_output_bytes: 64,
                timeout_ms: None,
                on_output_chunk: None,
                replay_capability: Arc::new(UnsavedReplay),
                artifacts: None,
                yield_time_ms: 0,
                cancel_flag: None,
            })
            .await;
        assert!(matches!(refused, Err(ManagedExecutionError::ExecutionIdentityConflict)));
        assert!(runtime.state_for("laundered").is_none());
    });
}

#[test]
fn a_forced_stop_reports_a_run_lost_once_its_settle_window_closes() {
    block_on(async {
        let clock = FixedClock::new();
        let runtime = Runtime::init(
            Some(Arc::new(StalledPipeline) as Arc<dyn PipelineSpawn>),
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            TargetOs::Linux,
        );
        let context = CommandContext::new("sleep 30", "/tmp", false, TargetOs::Linux)
            .with_environment(CommandEnvironment::Legacy);
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::Yolo,
        };
        let started = runtime
            .start_captured(StartCapturedInput {
                execution_id: "stalled".to_owned(),
                command: context.command.clone(),
                cwd: context.resolved_cwd.clone(),
                environment: context.environment.clone(),
                authority,
                max_output_bytes: 4096,
                timeout_ms: None,
                on_output_chunk: None,
                replay_capability: Arc::new(UnsavedReplay),
                artifacts: None,
                yield_time_ms: 10,
                cancel_flag: None,
            })
            .await
            .expect("the run starts");
        runtime
            .commit_delivery("stalled", started.reservation_id)
            .expect("initial suffix commits");

        let stopped = runtime.stop("stalled", true).await.expect("the stop answers");
        assert_eq!(stopped.snapshot.state, SnapshotState::Lost);
        assert!(stopped.snapshot.output_incomplete);
        assert_eq!(stopped.snapshot.error_name.as_deref(), Some("StopSettlementTimedOut"));
    });
}

#[test]
fn a_run_to_the_end_that_stops_being_waited_for_is_forgotten_and_its_command_dropped() {
    let clock = FixedClock::new();
    let runtime = Runtime::init(
        Some(Arc::new(StalledPipeline)),
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        TargetOs::Linux,
    );
    let context =
        CommandContext::new("sleep 300", "/tmp", false, TargetOs::Linux).with_environment(CommandEnvironment::Legacy);
    let input = |index: usize| StartCapturedInput {
        execution_id: format!("dropped-{index}"),
        command: context.command.clone(),
        cwd: context.resolved_cwd.clone(),
        environment: context.environment.clone(),
        authority: CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::Yolo,
        },
        max_output_bytes: 4096,
        timeout_ms: None,
        on_output_chunk: None,
        replay_capability: Arc::new(UnsavedReplay),
        artifacts: None,
        yield_time_ms: 0,
        cancel_flag: None,
    };
    // Past the number of runs that may be live at once, so one that lingered
    // would leave no room for the next.
    for index in 0..=contract::MAX_LIVE_ENTRIES {
        let mut run = Box::pin(runtime.run_to_the_end(input(index)));
        let mut task = Context::from_waker(std::task::Waker::noop());
        assert!(run.as_mut().poll(&mut task).is_pending());
        assert_eq!(runtime.list().len(), 1);
        drop(run);
        assert!(runtime.list().is_empty());
    }
}
