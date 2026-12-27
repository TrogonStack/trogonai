use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_host::{
    Command, ExitStatus, OutputCompleteness, Pipeline, PipelineEvent, PipelineEvents, PipelineSpawn, PipelineStream,
    ProcessError, ProcessSpawn, RetainedProcess,
};

use super::{
    DrainStop, NATURAL_COMPLETION_DRAIN_MAX_BYTES, NATURAL_COMPLETION_WAIT, NativeProcessSpawn, NaturalDrain, Outlet,
    RunningPipeline, TERMINATION_GRACE, reader,
};
use crate::bounded::EVENT_BACKLOG;
use crate::scratch::TempTree;
use rustix::process::{Pid, Signal, getpgid, getpgrp, kill_process_group};

fn drained(events: PipelineEvents) -> (String, String, Option<ExitStatus>) {
    block_on(async move {
        let mut out = String::new();
        let mut err = String::new();
        let mut status = None;
        let mut events = events;
        while let Some(event) = events.next().await {
            match event.expect("the pipeline reported an event") {
                PipelineEvent::Wrote { stream, bytes, .. } => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    match stream {
                        PipelineStream::Stdout => out.push_str(&text),
                        PipelineStream::Stderr => err.push_str(&text),
                    }
                }
                PipelineEvent::Ended { status: ended, .. } => status = Some(ended),
            }
        }
        (out, err, status)
    })
}

#[test]
fn a_pipeline_reports_what_its_last_stage_wrote_and_nothing_in_between() {
    let events = block_on(
        NativeProcessSpawn::new().start(Pipeline::of(vec![shell("printf 'one\ntwo\nthree\n'"), shell("wc -l")])),
    )
    .expect("both stages started");

    let (out, err, status) = drained(events);

    assert_eq!(out.trim(), "3");
    assert!(err.is_empty(), "nothing wrote to standard error: {err:?}");
    assert_eq!(status, Some(ExitStatus::Code(0)));
}

#[test]
fn every_stage_reports_what_it_said_about_itself() {
    let events = block_on(NativeProcessSpawn::new().start(Pipeline::of(vec![
        shell("printf 'upstream spoke\n' >&2; printf body"),
        shell("printf 'downstream spoke\n' >&2; cat"),
    ])))
    .expect("both stages started");

    let (out, err, _) = drained(events);

    assert_eq!(out, "body");
    assert!(err.contains("upstream spoke"), "{err:?}");
    assert!(err.contains("downstream spoke"), "{err:?}");
}

#[test]
fn a_command_that_replaced_its_environment_sees_only_what_it_named() {
    let mut command = shell("printf '%s|%s' \"$PATH\" \"$HOME\"");
    let mut only = std::collections::BTreeMap::new();
    only.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    command = command.with_only(only);

    let output = block_on(NativeProcessSpawn::new().run(command)).expect("the shell ran");

    assert_eq!(text(&output.stdout), "/usr/bin:/bin|");
}

#[test]
fn a_pipeline_that_outlasts_its_window_is_ended_rather_than_waited_for() {
    let events = block_on(
        NativeProcessSpawn::new().start(Pipeline::of(vec![shell("sleep 30")]).within(Duration::from_millis(50))),
    )
    .expect("the stage started");

    let ending = block_on(async move {
        let mut events = events;
        let mut last = None;
        while let Some(event) = events.next().await {
            last = Some(event);
        }
        last
    });

    assert!(matches!(ending, Some(Err(ProcessError::Timeout(_)))), "{ending:?}");
}

#[test]
fn a_stage_reads_what_the_pipeline_was_fed() {
    let events = block_on(
        NativeProcessSpawn::new()
            .start(Pipeline::of(vec![shell("cat")]).fed_with(b"a script the shell reads".to_vec())),
    )
    .expect("the stage started");

    let (out, _, status) = drained(events);

    assert_eq!(out, "a script the shell reads");
    assert_eq!(status, Some(ExitStatus::Code(0)));
}

#[test]
fn a_stage_fed_nothing_reads_a_standard_input_already_at_its_end() {
    let events = block_on(NativeProcessSpawn::new().start(Pipeline::of(vec![shell("cat; printf done")])))
        .expect("the stage started");

    let (out, _, _) = drained(events);

    assert_eq!(out, "done");
}

fn shell(script: &str) -> Command {
    Command::new("/bin/sh").arg("-c").arg(script)
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("a shell wrote text")
}

#[test]
fn a_program_is_found_the_way_the_platform_finds_one() {
    let output = block_on(NativeProcessSpawn::new().run(Command::new("sh").arg("-c").arg("printf found")))
        .expect("sh is on the path of anything that can run these tests");

    assert_eq!(text(&output.stdout), "found");
    assert!(output.status.is_success());
}

#[test]
fn the_variables_a_command_names_reach_the_child() {
    let mut command = shell("printf '%s' \"$TROGONAI_SPAWN_CONTRACT\"");
    command
        .env
        .insert("TROGONAI_SPAWN_CONTRACT".to_owned(), "child-only".to_owned());

    let output = block_on(NativeProcessSpawn::new().run(command)).expect("the shell ran");

    assert_eq!(text(&output.stdout), "child-only");
}

#[test]
fn what_the_command_does_not_name_the_child_still_inherits() {
    // `Command::env` is documented as an overlay, so a command that names one variable is not a command that unset every other one.
    let output = block_on(NativeProcessSpawn::new().run(shell("printf '%s' \"$PATH\""))).expect("the shell ran");

    assert!(
        !output.stdout.is_empty(),
        "an overlay that named nothing left the parent's environment alone"
    );
}

#[test]
fn a_command_runs_in_the_directory_it_names() {
    let tree = TempTree::new("process-cwd");
    let expected = std::fs::canonicalize(tree.root()).expect("the directory was just created");

    let output =
        block_on(NativeProcessSpawn::new().run(Command::new("/bin/pwd").current_dir(&expected))).expect("pwd ran");

    assert_eq!(text(&output.stdout).trim_end(), expected.to_string_lossy());
}

#[test]
fn the_bytes_a_command_carries_are_its_input() {
    let mut command = shell("read value; printf 'out:%s' \"$value\"");
    command.stdin = Some(b"value\n".to_vec());

    let output = block_on(NativeProcessSpawn::new().run(command)).expect("the shell ran");

    assert_eq!(text(&output.stdout), "out:value");
}

#[test]
fn a_command_with_nothing_to_say_hands_the_child_an_ended_input() {
    // Not merely empty: a child that inherited the parent's own standard
    // input would block here until something typed at it, and the deadline
    // is what would report that instead of the test.
    let output = block_on(NativeProcessSpawn::new().run(shell("cat; printf ended").timeout(Duration::from_secs(10))))
        .expect("cat reached the end of its input");

    assert_eq!(text(&output.stdout), "ended");
}

#[test]
fn the_two_streams_come_back_apart() {
    let output = block_on(NativeProcessSpawn::new().run(shell("printf out; printf err >&2"))).expect("the shell ran");

    assert_eq!(text(&output.stdout), "out");
    assert_eq!(text(&output.stderr), "err");
}

#[test]
fn a_child_that_says_more_than_a_pipe_holds_is_still_read_to_the_end() {
    let output = block_on(NativeProcessSpawn::new().run(shell(
        "for _ in $(seq 1 20000); do printf 'aaaaaaaaaaaaaaaaaaaa'; done >&2; printf done",
    )))
    .expect("the shell ran");

    assert_eq!(text(&output.stdout), "done");
    assert_eq!(output.stderr.len(), 20_000 * 20);
}

#[test]
fn the_program_nobody_has_is_named_in_the_refusal() {
    let error =
        block_on(NativeProcessSpawn::new().run(Command::new("trogonai-contract-executable-that-does-not-exist")))
            .expect_err("nothing by that name is installed");

    match error {
        ProcessError::NotFound(program) => {
            assert_eq!(program, "trogonai-contract-executable-that-does-not-exist");
        }
        other => panic!("a missing program is not {other:?}"),
    }
}

#[test]
fn a_command_that_names_no_program_never_reaches_the_platform() {
    let error = block_on(NativeProcessSpawn::new().run(Command::new(""))).expect_err("an empty name is not a program");

    assert!(matches!(error, ProcessError::SpawnFailed(_)));
}

#[test]
fn the_code_a_command_exits_with_comes_back() {
    let output = block_on(NativeProcessSpawn::new().run(shell("exit 23"))).expect("sh ran");

    assert_eq!(output.status, ExitStatus::Code(23));
    assert!(!output.status.is_success());
}

#[test]
fn a_command_a_signal_ended_says_so_rather_than_reporting_a_code() {
    let output = block_on(NativeProcessSpawn::new().run(shell("kill -TERM $$"))).expect("sh ran");

    assert_eq!(output.status, ExitStatus::Signal(15));
}

#[test]
fn a_command_that_outlives_its_deadline_is_reported_as_late_not_as_output() {
    let started = std::time::Instant::now();
    let error = block_on(NativeProcessSpawn::new().run(shell("sleep 30").timeout(Duration::from_millis(150))))
        .expect_err("the sleep outlived its deadline");

    assert!(matches!(error, ProcessError::Timeout(limit) if limit == Duration::from_millis(150)));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a deadline that has to wait for the command is not a deadline"
    );
}

#[test]
fn a_retaining_deadline_keeps_bytes_printed_before_the_kill() {
    let retained = block_on(NativeProcessSpawn::new().run_cancellable_retaining(
        shell("printf 'kept\\n'; sleep 30").timeout(Duration::from_millis(200)),
        &trogonai_harness_host::CancelToken::new(),
    ))
    .expect("the retaining run answered");

    match retained {
        RetainedProcess::TimedOut { timeout, output } => {
            assert_eq!(timeout, Duration::from_millis(200));
            assert!(
                text(&output.stdout).contains("kept"),
                "timeout dropped the bytes already printed: {:?}",
                output.stdout
            );
        }
        other => panic!("expected a timeout that still holds output, got {other:?}"),
    }
}

#[test]
fn an_ordinary_deadline_still_hides_the_captured_bytes() {
    let error = block_on(
        NativeProcessSpawn::new().run(shell("printf 'kept\\n'; sleep 30").timeout(Duration::from_millis(200))),
    )
    .expect_err("ordinary callers still see a timeout");

    assert!(matches!(error, ProcessError::Timeout(_)));
}

#[test]
fn cancellation_reaps_a_real_probe_and_ends_its_descendant_before_returning() {
    let tree = TempTree::new("cancelled-version-probe");
    let record = tree.path("descendant");
    let script = format!(
        "sh -c 'trap \"\" TERM; sleep 3' & printf '%s' \"$!\" > {}; wait",
        record.to_string_lossy()
    );
    let cancel = trogonai_harness_host::CancelToken::new();
    let requested = cancel.clone();
    let recorded = record.clone();
    let trigger = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !recorded.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        requested.cancel();
    });
    let started = std::time::Instant::now();
    let error =
        block_on(NativeProcessSpawn::new().run_cancellable(shell(&script).timeout(Duration::from_secs(2)), &cancel))
            .expect_err("the probe must stop when cancellation arrives");
    trigger.join().expect("cancellation trigger completed");
    assert!(matches!(error, ProcessError::Cancelled), "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));
    let descendant: i32 = std::fs::read_to_string(record)
        .expect("the child recorded its descendant")
        .trim()
        .parse()
        .expect("a process id was recorded");
    assert!(gone(descendant), "the cancelled probe leaked its descendant");
}

#[test]
fn a_deadline_ends_a_term_ignoring_descendant_even_when_the_leader_exits_first() {
    let tree = TempTree::new("term-ignoring-descendant");
    let record = tree.path("descendant");
    let script = format!(
        "sh -c 'trap \"\" TERM; sleep 3' & printf '%s' \"$!\" > {}; wait",
        record.to_string_lossy()
    );
    let started = std::time::Instant::now();
    let error = block_on(NativeProcessSpawn::new().run(shell(&script).timeout(Duration::from_millis(150))))
        .expect_err("the descendant holds both captured output pipes open");
    assert!(matches!(error, ProcessError::Timeout(_)));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "waiting for descendant-held pipes exceeded the process deadline"
    );
    let descendant: i32 = std::fs::read_to_string(record)
        .expect("the descendant pid was recorded")
        .trim()
        .parse()
        .expect("a process id was recorded");
    assert!(gone(descendant), "the timed out command leaked its descendant");
}

#[test]
fn an_attached_deadline_terminates_only_its_direct_child_not_the_foreground_group() {
    let mut unrelated = std::process::Command::new("sleep")
        .arg("3")
        .spawn()
        .expect("an unrelated child shares the caller's foreground group");
    let started = std::time::Instant::now();
    let result = block_on(
        NativeProcessSpawn::new().run_attached(Command::new("sleep").arg("1.5").timeout(Duration::from_millis(100))),
    )
    .expect("the native host supports attached commands");
    let elapsed = started.elapsed();
    let unrelated_still_running = unrelated.try_wait().unwrap().is_none();
    let _ = unrelated.kill();
    let _ = unrelated.wait();
    assert!(matches!(result, Err(ProcessError::Timeout(_))));
    assert!(
        elapsed < Duration::from_secs(1),
        "attached timeout waited {elapsed:?} for the child"
    );
    assert!(
        unrelated_still_running,
        "attached timeout signalled an unrelated foreground child"
    );
}

#[test]
fn natural_command_completion_terminates_background_child_inheriting_pipes() {
    let tree = TempTree::new("naturally-exited-leader");
    let record = tree.path("descendant");
    let script = format!(
        "sleep 5 & printf '%s' \"$!\" > {}; printf done; exit 0",
        record.to_string_lossy()
    );
    let started = std::time::Instant::now();
    let output = block_on(NativeProcessSpawn::new().run(shell(&script).timeout(Duration::from_millis(500))))
        .expect("a leader that exited on its own keeps its exit");
    let elapsed = started.elapsed();

    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(text(&output.stdout), "done");
    assert!(
        elapsed < Duration::from_millis(500),
        "waited {elapsed:?} on a job the command owned"
    );
    assert!(gone(recorded(&record)), "the background job outlived the command");
}

#[test]
fn natural_command_completion_terminates_background_child_with_redirected_streams() {
    let tree = TempTree::new("redirected-background-child");
    let record = tree.path("descendant");
    let script = format!(
        "sleep 5 >/dev/null 2>&1 </dev/null & printf '%s' \"$!\" > {}; exit 0",
        record.to_string_lossy()
    );

    let output = block_on(NativeProcessSpawn::new().run(shell(&script)))
        .expect("a leader that exited on its own keeps its exit");

    assert_eq!(output.status, ExitStatus::Code(0));
    assert!(gone(recorded(&record)), "the background job outlived the command");
}

#[test]
fn natural_command_completion_keeps_a_daemon_that_detached_after_setsid() {
    let tree = TempTree::new("setsid-daemon");
    let daemon = Daemon::in_tree(&tree, "holds");

    let output = block_on(NativeProcessSpawn::new().run(daemon.started_by("printf done").timeout(TEN_SECONDS)))
        .expect("the command ran");

    let pids = daemon.pids();
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(text(&output.stdout), "done");
    assert!(pids.iter().all(|pid| alive(*pid)), "the daemon was stopped");
    stop(&pids);
}

#[test]
fn natural_command_completion_keeps_a_double_forked_daemon_and_its_children() {
    let tree = TempTree::new("double-forked-daemon");
    let daemon = Daemon::in_tree(&tree, "double");

    let output = block_on(NativeProcessSpawn::new().run(daemon.started_by("printf done").timeout(TEN_SECONDS)))
        .expect("the command ran");

    let pids = daemon.pids();
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(pids.len(), 2, "the daemon and its child: {pids:?}");
    assert!(pids.iter().all(|pid| alive(*pid)), "the daemon was stopped");
    stop(&pids);
}

#[test]
fn natural_command_completion_returns_while_a_detached_daemon_keeps_command_output() {
    let tree = TempTree::new("daemon-holding-output");
    let daemon = Daemon::in_tree(&tree, "holds");
    let started = std::time::Instant::now();

    let output = block_on(NativeProcessSpawn::new().run(daemon.started_by("printf BEFORE-EXIT").timeout(TEN_SECONDS)))
        .expect("the command ran");
    let elapsed = started.elapsed();

    let pids = daemon.pids();
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(text(&output.stdout), "BEFORE-EXIT");
    assert!(elapsed >= NATURAL_COMPLETION_WAIT, "returned after {elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "returned after {elapsed:?}");
    assert!(pids.iter().all(|pid| alive(*pid)), "the daemon was stopped");
    stop(&pids);
}

#[test]
fn natural_command_completion_keeps_a_detached_daemon_that_hides_its_descriptors() {
    let tree = TempTree::new("daemon-hiding-descriptors");
    let daemon = Daemon::in_tree(&tree, "quiet");
    let started = std::time::Instant::now();

    let output = block_on(NativeProcessSpawn::new().run(daemon.started_by("printf done"))).expect("the command ran");
    let elapsed = started.elapsed();

    let pids = daemon.pids();
    assert_eq!(output.status, ExitStatus::Code(0));
    assert!(
        elapsed < NATURAL_COMPLETION_WAIT,
        "a daemon holding nothing kept the run for {elapsed:?}"
    );
    assert!(pids.iter().all(|pid| alive(*pid)), "the daemon was stopped");
    stop(&pids);
}

#[test]
fn natural_completion_delivers_all_leftover_output() {
    let tree = TempTree::new("leftover-output");
    let daemon = Daemon::in_tree(&tree, "holds");

    let output = block_on(
        NativeProcessSpawn::new()
            .run(daemon.started_by("for _ in $(seq 1 20000); do printf 'aaaaaaaaaaaaaaaaaaaa'; done >&2; printf done")),
    )
    .expect("the command ran");

    stop(&daemon.pids());
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(text(&output.stdout), "done");
    assert_eq!(output.stderr.len(), 20_000 * 20);
    assert_eq!(output.completeness, OutputCompleteness::Complete);
}

#[test]
fn natural_completion_keeps_its_exit_when_the_deadline_passes_during_the_output_drain() {
    let tree = TempTree::new("deadline-during-drain");
    // The command finishes no earlier than `ready`, so a drain that ran to
    // its wait bound would end no earlier than `ready` plus that bound.
    let ready = Duration::from_secs(3);
    let daemon = Daemon::in_tree(&tree, "holds").ready_at(std::time::SystemTime::now() + ready);
    let started = std::time::Instant::now();

    let output = block_on(
        NativeProcessSpawn::new().run(
            daemon
                .started_by("printf done; exit 3")
                .timeout(ready + NATURAL_COMPLETION_WAIT / 2),
        ),
    )
    .expect("a command that finished inside its deadline is not late");
    let elapsed = started.elapsed();

    stop(&daemon.pids());
    assert_eq!(output.status, ExitStatus::Code(3));
    assert_eq!(text(&output.stdout), "done");
    assert_eq!(output.completeness, OutputCompleteness::Complete);
    assert!(
        elapsed < ready + NATURAL_COMPLETION_WAIT,
        "the drain outlived the deadline: {elapsed:?}"
    );
}

#[test]
fn natural_completion_keeps_complete_output_when_a_cancel_follows_the_commands_last_line() {
    let tree = TempTree::new("cancel-during-drain");
    let daemon = Daemon::in_tree(&tree, "holds");
    let job = BackgroundJob::in_tree(&tree);
    let cancel = trogonai_harness_host::CancelToken::new();
    let trigger = job.cancels_once_the_drain_began(&cancel);

    let output = block_on(
        NativeProcessSpawn::new().run_cancellable(
            daemon
                .started_by(&job.started_before("printf last-line"))
                .timeout(TEN_SECONDS),
            &cancel,
        ),
    )
    .expect("a cancel after the command finished does not undo its exit");
    let finished = std::time::Instant::now();
    let cancelled = trigger.join().expect("the cancel was sent");

    stop(&daemon.pids());
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(text(&output.stdout), "last-line");
    assert_eq!(output.completeness, OutputCompleteness::Complete);
    assert!(cancelled <= finished, "the drain ended before the cancel");
    assert!(
        finished - cancelled < NATURAL_COMPLETION_WAIT / 2,
        "the cancel did not end the drain: {:?}",
        finished - cancelled
    );
}

#[test]
fn natural_completion_reports_incomplete_output_when_a_cancel_cuts_the_drain() {
    let tree = TempTree::new("cancel-cuts-drain");
    let daemon = Daemon::in_tree(&tree, "trickles");
    let job = BackgroundJob::in_tree(&tree);
    let cancel = trogonai_harness_host::CancelToken::new();
    let trigger = job.cancels_once_the_drain_began(&cancel);

    let output = block_on(
        NativeProcessSpawn::polling_every(DRAIN_POLL).run_cancellable(
            daemon
                .started_by(&job.started_before("printf done; exit 2"))
                .timeout(TEN_SECONDS),
            &cancel,
        ),
    )
    .expect("a cancel after the command finished does not undo its exit");
    trigger.join().expect("the cancel was sent");

    stop(&daemon.pids());
    assert_eq!(output.status, ExitStatus::Code(2));
    assert_eq!(output.completeness, OutputCompleteness::Incomplete);
}

#[test]
fn natural_completion_reports_incomplete_output_when_the_deadline_cuts_the_drain() {
    let tree = TempTree::new("deadline-cuts-drain");
    // The command finishes no earlier than `ready`, however fast the daemon
    // starts, and its deadline falls inside the drain's wait bound after
    // that, however late a loaded machine lets the command finish.
    let ready = Duration::from_secs(3);
    let deadline = ready + NATURAL_COMPLETION_WAIT * 4 / 5;
    let daemon = Daemon::in_tree(&tree, "trickles").ready_at(std::time::SystemTime::now() + ready);

    let output =
        block_on(NativeProcessSpawn::polling_every(DRAIN_POLL).run(daemon.started_by("printf done").timeout(deadline)))
            .expect("a command that finished inside its deadline is not late");

    stop(&daemon.pids());
    assert_eq!(output.status, ExitStatus::Code(0));
    assert_eq!(output.completeness, OutputCompleteness::Incomplete);
}

#[test]
fn natural_completion_stops_waiting_on_a_detached_daemon_that_keeps_writing() {
    let tree = TempTree::new("daemon-that-keeps-writing");
    let daemon = Daemon::in_tree(&tree, "writes");
    let started = std::time::Instant::now();

    let output = block_on(NativeProcessSpawn::new().run(daemon.started_by("printf done").timeout(TEN_SECONDS)))
        .expect("the command ran");
    let elapsed = started.elapsed();

    stop(&daemon.pids());
    assert_eq!(output.status, ExitStatus::Code(0));
    assert!(
        output.stdout.windows(4).any(|window| window == b"done"),
        "the command's own output was kept"
    );
    assert!(elapsed < Duration::from_secs(5), "returned after {elapsed:?}");
}

#[test]
fn natural_completion_drain_counts_every_wait_and_cuts_output_only_before_the_leftover_is_read() {
    let now = std::time::Instant::now();
    let mut drain = NaturalDrain::default();
    // Leftover output reads without waiting, however slowly it is delivered.
    drain.record(4096, false, Duration::ZERO);
    assert_eq!(drain.stop(now, false, None), None);
    assert!(drain.cuts_command_output(DrainStop::Cancelled));
    assert!(drain.cuts_command_output(DrainStop::Deadline));
    assert!(!drain.cuts_command_output(DrainStop::WaitLimit));
    assert!(!drain.cuts_command_output(DrainStop::ByteLimit));

    // Waits count even when a detached writer's output ends them.
    drain.record(16, false, NATURAL_COMPLETION_WAIT - Duration::from_nanos(1));
    assert_eq!(drain.stop(now, false, None), None);
    drain.record(16, false, Duration::from_nanos(1));
    assert_eq!(drain.stop(now, false, None), Some(DrainStop::WaitLimit));

    // A read that returns nothing restarts a confirmation.
    drain.confirming = true;
    drain.record(0, false, Duration::ZERO);
    assert!(!drain.confirming);
    assert!(drain.cuts_command_output(DrainStop::Cancelled));

    // A read that finds nothing for a whole poll shows the command's own
    // output is done.
    drain.record(0, true, Duration::ZERO);
    assert!(!drain.cuts_command_output(DrainStop::Cancelled));
    assert!(!drain.cuts_command_output(DrainStop::Deadline));

    let mut busy = NaturalDrain::default();
    let deadline = now + Duration::from_millis(500);
    assert_eq!(busy.stop(now, true, None), Some(DrainStop::Cancelled));
    assert_eq!(busy.stop(deadline, false, Some(deadline)), Some(DrainStop::Deadline));
    assert_eq!(busy.stop(now, false, Some(deadline)), None);
    busy.record(NATURAL_COMPLETION_DRAIN_MAX_BYTES, false, Duration::ZERO);
    assert_eq!(busy.stop(now, false, None), Some(DrainStop::ByteLimit));

    // A stop that would cut the command's output waits for one more read.
    let mut cancelled = NaturalDrain::default();
    assert_eq!(cancelled.settle(now, true, None), None);
    assert!(cancelled.confirming);
    cancelled.record(16, false, Duration::ZERO);
    assert_eq!(cancelled.settle(now, true, None), Some(DrainStop::Cancelled));
}

#[test]
fn a_pipeline_that_ended_on_its_own_keeps_a_detached_daemon_and_ends_with_its_status() {
    let tree = TempTree::new("pipeline-setsid-daemon");
    let daemon = Daemon::in_tree(&tree, "holds");
    let started = std::time::Instant::now();

    let events = block_on(
        NativeProcessSpawn::new()
            .start(Pipeline::of(vec![daemon.started_by("printf done; exit 4")]).within(TEN_SECONDS)),
    )
    .expect("the stage started");
    let seen = every_event(events, Duration::ZERO);
    let elapsed = started.elapsed();

    let pids = daemon.pids();
    assert!(pids.iter().all(|pid| alive(*pid)), "the daemon was stopped");
    stop(&pids);
    assert!(
        matches!(
            seen.last(),
            Some(PipelineEvent::Ended {
                status: ExitStatus::Code(4),
                ..
            })
        ),
        "{seen:?}"
    );
    assert!(elapsed < Duration::from_secs(5), "returned after {elapsed:?}");
}

#[test]
fn a_pipeline_that_ended_on_its_own_takes_its_background_job_with_it() {
    let tree = TempTree::new("pipeline-background-job");
    let record = tree.path("descendant");
    let script = format!(
        "sleep 5 & printf '%s' \"$!\" > {}; printf done",
        record.to_string_lossy()
    );
    let started = std::time::Instant::now();

    let events =
        block_on(NativeProcessSpawn::new().start(Pipeline::of(vec![shell(&script)]))).expect("the stage started");
    let (out, _, status) = drained(events);

    assert_eq!(out, "done");
    assert_eq!(status, Some(ExitStatus::Code(0)));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(gone(recorded(&record)), "the background job outlived the pipeline");
}

#[test]
fn natural_completion_delivers_all_leftover_output_to_a_slow_consumer() {
    let tree = TempTree::new("pipeline-slow-consumer");
    let daemon = Daemon::in_tree(&tree, "holds");

    let events = block_on(NativeProcessSpawn::new().start(Pipeline::of(vec![
        daemon.started_by("for _ in $(seq 1 20000); do printf 'aaaaaaaaaaaaaaaaaaaa'; done"),
    ])))
    .expect("the stage started");
    let seen = every_event(events, Duration::from_millis(2));

    stop(&daemon.pids());
    let written: usize = seen
        .iter()
        .map(|event| match event {
            PipelineEvent::Wrote { bytes, .. } => bytes.len(),
            PipelineEvent::Ended { .. } => 0,
        })
        .sum();
    assert_eq!(written, 20_000 * 20);
    assert!(
        matches!(
            seen.last(),
            Some(PipelineEvent::Ended {
                status: ExitStatus::Code(0),
                completeness: OutputCompleteness::Complete,
            })
        ),
        "the run ended last"
    );
}

/// Every way a run that takes everything with it can end, each leaving a
/// daemon in a session of its own behind if nothing looked for it.
#[test]
fn a_run_that_ends_detached_processes_leaves_none_however_it_ended() {
    let spawner = NativeProcessSpawn::new();
    for mode in ["holds", "double", "quiet"] {
        let tree = TempTree::new("ends-detached");
        let daemon = Daemon::in_tree(&tree, mode);
        let output = block_on(spawner.run(daemon.started_by("printf done").timeout(TEN_SECONDS).ending_detached()))
            .expect("the command ran");
        assert_eq!(text(&output.stdout), "done", "{mode}");
        assert!(
            daemon.pids().iter().all(|pid| gone(*pid)),
            "{mode} outlived the command"
        );

        let tree = TempTree::new("ends-detached-late");
        let daemon = Daemon::in_tree(&tree, mode);
        let late = daemon
            .started_by("exec sleep 30")
            .timeout(Duration::from_secs(2))
            .ending_detached();
        assert!(matches!(block_on(spawner.run(late)), Err(ProcessError::Timeout(_))));
        assert!(
            daemon.pids().iter().all(|pid| gone(*pid)),
            "{mode} outlived the deadline"
        );

        let tree = TempTree::new("ends-detached-pipeline");
        let daemon = Daemon::in_tree(&tree, mode);
        let pipeline = Pipeline::of(vec![daemon.started_by("printf done; exit 4")])
            .within(TEN_SECONDS)
            .ending_detached();
        let (out, _, status) = drained(block_on(spawner.start(pipeline)).expect("the stage started"));
        assert_eq!((out.as_str(), status), ("done", Some(ExitStatus::Code(4))), "{mode}");
        assert!(
            daemon.pids().iter().all(|pid| gone(*pid)),
            "{mode} outlived the pipeline"
        );

        let tree = TempTree::new("ends-detached-dropped");
        let daemon = Daemon::in_tree(&tree, mode);
        let pipeline = Pipeline::of(vec![daemon.started_by("printf up; exec sleep 30")]).ending_detached();
        block_on(async {
            let mut events = spawner.start(pipeline).await.expect("the stage started");
            let _ = events.next().await;
        });
        assert!(
            daemon.pids().iter().all(|pid| gone(*pid)),
            "{mode} outlived the dropped run"
        );
    }
}

/// Its pipes are closed while it runs on, so only its own exit or a deadline
/// says when it is over.
#[test]
fn a_run_that_ends_detached_processes_holds_a_silent_command_to_its_deadline() {
    let started = std::time::Instant::now();
    let pipeline = Pipeline::of(vec![shell("exec >&- 2>&-; exec sleep 30")])
        .within(Duration::from_millis(300))
        .ending_detached();
    let events = block_on(NativeProcessSpawn::new().start(pipeline)).expect("the stage started");
    let last = block_on(events.collect::<Vec<_>>()).pop();
    assert!(matches!(last, Some(Err(ProcessError::Timeout(_)))), "{last:?}");
    assert!(started.elapsed() < TEN_SECONDS, "{:?}", started.elapsed());
}

/// A door a reader waits at until a test opens it.
#[derive(Default)]
struct Gate {
    open: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
}

impl Gate {
    fn open(&self) {
        *self.open.lock().expect("the gate lock") = true;
        self.opened.notify_all();
    }

    fn wait(&self) {
        let mut open = self.open.lock().expect("the gate lock");
        while !*open {
            open = self.opened.wait(open).expect("the gate lock");
        }
    }
}

/// Opens its gate when dropped, so a failed assertion never leaves a reader
/// thread waiting for good.
struct OpensOnDrop(std::sync::Arc<Gate>);

impl Drop for OpensOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// A stream whose first read waits until the gate is open.
struct HeldBack<R> {
    source: R,
    gate: std::sync::Arc<Gate>,
}

impl<R: std::io::Read> std::io::Read for HeldBack<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.gate.wait();
        self.source.read(buffer)
    }
}

#[test]
fn natural_completion_counts_only_what_is_left_in_the_pipes_against_the_drain_budget() {
    // The command writes more than the drain's budget to standard output while
    // it runs, then a line to standard error. Standard error is read by a
    // reader held back until the supervisor has polled the drain once and gone
    // on, so its line is still in the pipe when the drain starts. A budget that
    // counted what was read while the command ran would end the drain at that
    // first poll, and the line would be dropped.
    let spawn = NativeProcessSpawn::new();
    let written = NATURAL_COMPLETION_DRAIN_MAX_BYTES + NATURAL_COMPLETION_DRAIN_MAX_BYTES / 2;
    let pipeline = Pipeline::of(vec![shell(&format!(
        "head -c {written} /dev/zero; printf 'err\\n' >&2"
    ))]);
    let mut child = spawn
        .stage(&pipeline.stages[0], None, None, false, None)
        .expect("the stage started");
    let leader = Some(child.id());
    let stdout = child.stdout.take().expect("standard output is piped");
    let stderr = child.stderr.take().expect("standard error is piped");

    let gate = Arc::new(Gate::default());
    let _opens = OpensOnDrop(Arc::clone(&gate));
    let polls = Arc::new(AtomicUsize::new(0));
    let (sender, receiver) = futures_channel::mpsc::channel(EVENT_BACKLOG);
    let outlet = Outlet::watched(sender, {
        let gate = Arc::clone(&gate);
        let polls = Arc::clone(&polls);
        // The first poll finds nothing yet to stop for under either budget;
        // the second one is reached only if the first left the drain going.
        move || {
            if polls.fetch_add(1, Ordering::AcqRel) + 1 == 2 {
                gate.open();
            }
        }
    });
    let readers = vec![
        reader(stdout, 0, PipelineStream::Stdout, outlet.clone()),
        reader(
            HeldBack {
                source: stderr,
                gate: Arc::clone(&gate),
            },
            0,
            PipelineStream::Stderr,
            outlet.clone(),
        ),
    ];
    let dropped = Arc::new(AtomicBool::new(false));
    let supervisor = spawn.supervise(pipeline, vec![child], leader, readers, outlet, &dropped, None);
    let events: PipelineEvents = Box::pin(RunningPipeline {
        events: receiver,
        dropped,
        supervisor: Some(supervisor),
    });

    let seen = Mutex::new(Vec::new());
    block_on(async {
        let mut events = events;
        while let Some(event) = events.next().await {
            seen.lock()
                .expect("the event lock")
                .push(event.expect("the pipeline reported an event"));
        }
    });

    let seen = seen.into_inner().expect("the event lock");
    let mut out = 0;
    let mut err = Vec::new();
    for event in &seen {
        if let PipelineEvent::Wrote { stream, bytes, .. } = event {
            match stream {
                PipelineStream::Stdout => out += bytes.len(),
                PipelineStream::Stderr => err.extend_from_slice(bytes),
            }
        }
    }
    assert_eq!(err, b"err\n", "the line left in standard error was dropped");
    assert_eq!(out, written);
    assert!(
        matches!(
            seen.last(),
            Some(PipelineEvent::Ended {
                status: ExitStatus::Code(0),
                completeness: OutputCompleteness::Complete,
            })
        ),
        "the run ended last, complete: {:?}",
        seen.last()
    );
}

#[test]
fn a_pipeline_whose_drain_a_cancel_cuts_reports_incomplete_output() {
    let tree = TempTree::new("pipeline-cancel-cuts-drain");
    let daemon = Daemon::in_tree(&tree, "trickles");
    let job = BackgroundJob::in_tree(&tree);
    let cancel = trogonai_harness_host::CancelToken::new();
    let trigger = job.cancels_once_the_drain_began(&cancel);

    let events =
        block_on(NativeProcessSpawn::polling_every(DRAIN_POLL).start(
            Pipeline::of(vec![daemon.started_by(&job.started_before("printf done"))]).stopped_by(cancel.clone()),
        ))
        .expect("the stage started");
    let seen = every_event(events, Duration::ZERO);
    trigger.join().expect("the cancel was sent");

    stop(&daemon.pids());
    assert!(
        matches!(
            seen.last(),
            Some(PipelineEvent::Ended {
                status: ExitStatus::Code(0),
                completeness: OutputCompleteness::Incomplete,
            })
        ),
        "{:?}",
        seen.last()
    );
}

#[test]
fn a_pipeline_cancelled_while_draining_keeps_the_status_it_ended_with() {
    let tree = TempTree::new("pipeline-cancel-during-drain");
    let daemon = Daemon::in_tree(&tree, "writes");
    let job = BackgroundJob::in_tree(&tree);
    let cancel = trogonai_harness_host::CancelToken::new();
    let trigger = job.cancels_once_the_drain_began(&cancel);

    let events =
        block_on(NativeProcessSpawn::new().start(
            Pipeline::of(vec![daemon.started_by(&job.started_before("printf done"))]).stopped_by(cancel.clone()),
        ))
        .expect("the stage started");
    let seen = every_event(events, Duration::ZERO);
    trigger.join().expect("the cancel was sent");

    stop(&daemon.pids());
    assert!(
        matches!(
            seen.last(),
            Some(PipelineEvent::Ended {
                status: ExitStatus::Code(0),
                ..
            })
        ),
        "a cancel after the stage finished does not undo its exit"
    );
}

#[test]
fn a_pipeline_cancelled_while_running_still_ends_its_detached_daemons_pipes_in_bounded_time() {
    let tree = TempTree::new("pipeline-cancel-with-daemon");
    let daemon = Daemon::in_tree(&tree, "holds");
    let cancel = trogonai_harness_host::CancelToken::new();
    let requested = cancel.clone();
    let marker = daemon.record.clone();
    let trigger = std::thread::spawn(move || {
        while !marker.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        requested.cancel();
    });
    let started = std::time::Instant::now();

    let events = block_on(
        NativeProcessSpawn::new().start(Pipeline::of(vec![daemon.started_by("sleep 30")]).stopped_by(cancel.clone())),
    )
    .expect("the stage started");
    let ending = block_on(async move {
        let mut events = events;
        let mut last = None;
        while let Some(event) = events.next().await {
            last = Some(event);
        }
        last
    });
    let elapsed = started.elapsed();
    trigger.join().expect("the cancel was sent");

    stop(&daemon.pids());
    assert!(matches!(ending, Some(Err(ProcessError::Cancelled))), "{ending:?}");
    assert!(
        elapsed < TERMINATION_GRACE + Duration::from_secs(7),
        "a pipe a daemon kept held the cancelled run for {elapsed:?}"
    );
}

#[test]
fn a_command_that_finishes_inside_its_deadline_is_left_alone() {
    let output = block_on(NativeProcessSpawn::new().run(shell("printf ok").timeout(Duration::from_secs(30))))
        .expect("the shell ran well inside its deadline");

    assert_eq!(text(&output.stdout), "ok");
}

#[test]
fn the_deadline_ends_the_pipeline_the_command_started_and_not_only_the_command() {
    let tree = TempTree::new("process-group");
    let record = tree.path("descendant");
    let script = format!("sleep 30 & printf '%s' \"$!\" > {}; wait", record.to_string_lossy());

    let error = block_on(NativeProcessSpawn::new().run(shell(&script).timeout(Duration::from_millis(300))))
        .expect_err("the wait outlived its deadline");
    assert!(matches!(error, ProcessError::Timeout(_)));

    let recorded = std::fs::read_to_string(&record).expect("the shell recorded its background job");
    let descendant: i32 = recorded.trim().parse().expect("a process id was written");
    assert!(
        gone(descendant),
        "the backgrounded sleep outlived the command that started it"
    );
}

const TEN_SECONDS: Duration = Duration::from_secs(10);

/// Starts a daemon that moves to a session of its own, the way a tool
/// starts a background server. `holds` keeps the command's output pipes,
/// `quiet` lets go of every descriptor, `writes` keeps writing to output,
/// and `double` forks twice and starts a child of its own.
const DAEMON: &str = r#"
import os, subprocess, sys, time
record, mode = sys.argv[1], sys.argv[2]
if mode == "double" and os.fork():
    os._exit(0)
os.setsid()
child = None
if mode == "double":
    if os.fork():
        os._exit(0)
    child = subprocess.Popen(["sleep", "30"])
if mode == "quiet":
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
if len(sys.argv) > 3:
    time.sleep(max(0.0, float(sys.argv[3]) - time.time()))
pids = [os.getpid()] + ([child.pid] if child else [])
with open(record + ".tmp", "w") as f:
    f.write(" ".join(map(str, pids)))
os.rename(record + ".tmp", record)
end = time.time() + 30
while time.time() < end:
    if mode in ("writes", "trickles"):
        try:
            os.write(1, b"x" * (65536 if mode == "writes" else 1024))
        except OSError:
            break
        if mode == "trickles":
            time.sleep(0.001)
    else:
        time.sleep(0.1)
"#;

/// How often a drain test polls. A poll this long sees a trickling daemon
/// write in every one, however a loaded machine schedules it, so the
/// drain never mistakes it for the end of the command's output.
const DRAIN_POLL: Duration = Duration::from_millis(200);

/// A job the command leaves running in its own process group.
///
/// Natural completion ends the group before it drains, so the job being
/// gone is the moment the drain began, whatever the machine's load.
struct BackgroundJob {
    record: std::path::PathBuf,
}

impl BackgroundJob {
    fn in_tree(tree: &TempTree) -> Self {
        Self {
            record: tree.path("job.pid"),
        }
    }

    /// `rest`, run after the job has started and recorded itself.
    fn started_before(&self, rest: &str) -> String {
        let record = self.record.to_string_lossy();
        format!("sleep 30 & echo $! > {record}.tmp && mv {record}.tmp {record}; {rest}")
    }

    /// Cancels as soon as the job is gone, which is once the command has
    /// finished on its own and its output is being drained, and says when.
    fn cancels_once_the_drain_began(
        &self,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> std::thread::JoinHandle<std::time::Instant> {
        let record = self.record.clone();
        let requested = cancel.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let job = loop {
                if let Ok(pid) = std::fs::read_to_string(&record) {
                    break pid.trim().parse().expect("a process id was recorded");
                }
                assert!(started.elapsed() < TEN_SECONDS * 3, "the job never started");
                std::thread::sleep(Duration::from_millis(1));
            };
            while alive(job) {
                assert!(started.elapsed() < TEN_SECONDS * 3, "the job was never ended");
                std::thread::sleep(Duration::from_millis(1));
            }
            let cancelled = std::time::Instant::now();
            requested.cancel();
            cancelled
        })
    }
}

struct Daemon {
    script: std::path::PathBuf,
    record: std::path::PathBuf,
    mode: &'static str,
    ready_at: Option<std::time::SystemTime>,
}

impl Daemon {
    fn in_tree(tree: &TempTree, mode: &'static str) -> Self {
        let script = tree.path("daemon.py");
        std::fs::write(&script, DAEMON).expect("the daemon script was written");
        Self {
            script,
            record: tree.path("daemon.pids"),
            mode,
            ready_at: None,
        }
    }

    /// The same daemon, reporting itself detached no earlier than `at`.
    fn ready_at(mut self, at: std::time::SystemTime) -> Self {
        self.ready_at = Some(at);
        self
    }

    /// A command that starts the daemon, waits until it has detached,
    /// then runs `rest` and exits.
    fn started_by(&self, rest: &str) -> Command {
        let ready_at = self.ready_at.map_or_else(String::new, |at| {
            let since_epoch = at
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the clock is past the epoch");
            format!(" {}", since_epoch.as_secs_f64())
        });
        shell(&format!(
            "python3 {} {} {}{ready_at} & while [ ! -f {} ]; do sleep 0.01; done; {rest}",
            self.script.to_string_lossy(),
            self.record.to_string_lossy(),
            self.mode,
            self.record.to_string_lossy(),
        ))
    }

    fn pids(&self) -> Vec<i32> {
        std::fs::read_to_string(&self.record)
            .expect("the daemon recorded itself")
            .split_whitespace()
            .map(|pid| pid.parse().expect("a process id was recorded"))
            .collect()
    }
}

/// A test that fails before it stops its daemon still must not leave it
/// running, so whatever the daemon recorded goes with it, group and all.
impl Drop for Daemon {
    fn drop(&mut self) {
        let Ok(recorded) = std::fs::read_to_string(&self.record) else {
            return;
        };
        let pids: Vec<i32> = recorded.split_whitespace().filter_map(|pid| pid.parse().ok()).collect();
        for pid in pids.iter().filter_map(|pid| Pid::from_raw(*pid)) {
            if let Ok(group) = getpgid(Some(pid))
                && group != getpgrp()
            {
                let _ = kill_process_group(group, Signal::KILL);
            }
        }
        stop(&pids);
    }
}

fn every_event(events: PipelineEvents, pause: Duration) -> Vec<PipelineEvent> {
    block_on(async move {
        let mut events = events;
        let mut seen = Vec::new();
        while let Some(event) = events.next().await {
            seen.push(event.expect("the pipeline reported an event"));
            std::thread::sleep(pause);
        }
        seen
    })
}

fn recorded(record: &std::path::Path) -> i32 {
    std::fs::read_to_string(record)
        .expect("the command recorded its descendant")
        .trim()
        .parse()
        .expect("a process id was recorded")
}

/// Whether `pid` is still running. A killed orphan its reaper has not
/// collected yet is not, though `kill(pid, 0)` still finds it.
fn alive(pid: i32) -> bool {
    !crate::test_liveness::ended_or_awaiting_another_reaper(pid)
}

fn stop(pids: &[i32]) {
    for pid in pids.iter().filter_map(|pid| rustix::process::Pid::from_raw(*pid)) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

/// Whether `pid` stops running within a generous bound. A killed orphan
/// its reaper has not collected yet has stopped.
fn gone(pid: i32) -> bool {
    let deadline = std::time::Instant::now() + TERMINATION_GRACE * 20;
    loop {
        if crate::test_liveness::ended_or_awaiting_another_reaper(pid) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
