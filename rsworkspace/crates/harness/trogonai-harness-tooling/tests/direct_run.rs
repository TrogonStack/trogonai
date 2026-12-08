#![allow(clippy::expect_used)]

//! What a command that runs without a terminal runs in, and how it ends.

use trogonai_harness_host::process::ExitStatus;
use trogonai_harness_permissions::command_effect::{DirectReadOnlyPlan, EnvironmentProfile};
use trogonai_harness_tooling::command_contract::CommandStatus;
use trogonai_harness_tooling::direct_run::{
    DirectRunReport, RunControl, RunDeadline, Termination, TerminationCause, direct_result, elapsed_ms,
    environment_for_profile, foreground_status,
};

fn value(profile: EnvironmentProfile, name: &str) -> Option<&'static str> {
    environment_for_profile(profile)
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| *value)
}

#[test]
fn a_read_only_stage_sees_one_search_path_and_one_locale() {
    let profile = EnvironmentProfile::BasicReadOnly;

    assert_eq!(value(profile, "PATH"), Some("/usr/bin:/bin"));
    assert_eq!(value(profile, "LC_ALL"), Some("C"));
    assert_eq!(value(profile, "LANG"), Some("C"));
    assert_eq!(environment_for_profile(profile).len(), 3);
}

#[test]
fn git_inspection_reads_no_configuration_and_takes_no_lock() {
    let profile = EnvironmentProfile::GitReadOnly;

    assert_eq!(value(profile, "GIT_CONFIG_NOSYSTEM"), Some("1"));
    assert_eq!(value(profile, "GIT_CONFIG_GLOBAL"), Some("/dev/null"));
    assert_eq!(value(profile, "GIT_OPTIONAL_LOCKS"), Some("0"));
}

#[test]
fn git_inspection_neither_prompts_nor_pages() {
    let profile = EnvironmentProfile::GitReadOnly;

    assert_eq!(value(profile, "GIT_TERMINAL_PROMPT"), Some("0"));
    assert_eq!(value(profile, "GIT_PAGER"), Some("cat"));
    assert_eq!(value(profile, "PAGER"), Some("cat"));
}

#[test]
fn git_inspection_keeps_everything_a_read_only_stage_had() {
    for (name, setting) in environment_for_profile(EnvironmentProfile::BasicReadOnly) {
        assert_eq!(value(EnvironmentProfile::GitReadOnly, name), Some(*setting));
    }
}

#[test]
fn a_run_with_no_window_never_runs_out_of_time() {
    assert!(!RunDeadline::none().expired_at(i64::MAX));
}

#[test]
fn a_run_is_out_of_time_the_moment_its_window_closes() {
    let deadline = RunDeadline::new(1_000, 500);

    assert!(!deadline.expired_at(1_499));
    assert!(deadline.expired_at(1_500));
}

#[test]
fn nothing_interrupts_a_run_that_may_keep_going() {
    assert_eq!(RunControl::default().interruption(), None);
}

#[test]
fn a_person_who_asked_to_stop_is_told_that_is_why_it_stopped() {
    let control = RunControl {
        cancelled: true,
        deadline_expired: true,
    };

    assert_eq!(control.interruption(), Some(TerminationCause::Cancelled));
}

#[test]
fn a_run_that_outlasted_its_window_stopped_for_that() {
    let control = RunControl {
        cancelled: false,
        deadline_expired: true,
    };

    assert_eq!(control.interruption(), Some(TerminationCause::TimedOut));
}

#[test]
fn a_reader_that_stops_first_says_why_the_run_stopped() {
    let mut termination = Termination::running();
    assert!(!termination.is_stopping());

    termination.commit(TerminationCause::OutputLimit, RunControl::default());

    assert!(termination.is_stopping());
    assert_eq!(termination.cause(), Some(TerminationCause::OutputLimit));
}

#[test]
fn the_second_reader_to_stop_does_not_rewrite_the_reason() {
    let mut termination = Termination::running();
    termination.commit(TerminationCause::OutputLimit, RunControl::default());

    termination.commit(TerminationCause::OutputFailure, RunControl::default());

    assert_eq!(termination.cause(), Some(TerminationCause::OutputLimit));
}

#[test]
fn a_broken_pipe_after_a_cancellation_is_the_cancellation() {
    let mut termination = Termination::running();

    termination.commit(
        TerminationCause::OutputFailure,
        RunControl {
            cancelled: true,
            deadline_expired: false,
        },
    );

    assert_eq!(termination.cause(), Some(TerminationCause::Cancelled));
}

#[test]
fn a_reader_that_gave_up_when_the_clock_ran_out_reports_the_clock() {
    let mut termination = Termination::running();

    termination.commit(
        TerminationCause::OutputFailure,
        RunControl {
            cancelled: false,
            deadline_expired: true,
        },
    );

    assert_eq!(termination.cause(), Some(TerminationCause::TimedOut));
}

#[test]
fn a_run_takes_the_time_between_its_two_readings() {
    assert_eq!(elapsed_ms(1_000, 1_250), 250);
}

#[test]
fn a_clock_that_went_backwards_reports_no_time_at_all() {
    assert_eq!(elapsed_ms(1_000, 900), 0);
    assert_eq!(elapsed_ms(1_000, 1_000), 0);
}

#[test]
fn a_process_that_exited_is_reported_by_its_status() {
    assert_eq!(foreground_status(ExitStatus::Code(3)), CommandStatus::ExitCode(3));
}

#[test]
fn a_process_a_signal_ended_is_reported_by_that_signal() {
    assert_eq!(foreground_status(ExitStatus::Signal(9)), CommandStatus::Signal(9));
}

#[test]
fn a_direct_run_is_reported_like_any_other_finished_command() {
    let plan = DirectReadOnlyPlan {
        command: "git status".into(),
        cwd: "/ws".into(),
        stages: Vec::new(),
    };
    let report = DirectRunReport {
        status: ExitStatus::Code(0),
        stdout: "clean\n".into(),
        stderr: String::new(),
        stdout_bytes: 6,
        stderr_bytes: 0,
        duration_ms: 12,
    };

    let result = direct_result(&plan, &report);

    assert!(result.output.contains("clean"));
    let command = result
        .command_result
        .expect("a direct run finished with a command record");
    assert_eq!(command.command, "git status");
    assert_eq!(command.cwd, "/ws");
    assert_eq!(command.exit_code, Some(0));
    assert_eq!(command.stdout_bytes, 6);
    assert_eq!(command.duration_ms, Some(12));
}

#[test]
fn a_direct_run_a_signal_ended_says_so_and_not_that_it_exited() {
    let plan = DirectReadOnlyPlan {
        command: "sleep 100".into(),
        cwd: "/ws".into(),
        stages: Vec::new(),
    };
    let report = DirectRunReport {
        status: ExitStatus::Signal(15),
        stdout: String::new(),
        stderr: String::new(),
        stdout_bytes: 0,
        stderr_bytes: 0,
        duration_ms: 5,
    };

    let result = direct_result(&plan, &report);

    let command = result
        .command_result
        .expect("a direct run finished with a command record");
    assert_eq!(command.exit_code, None);
    assert_eq!(command.signal, Some(15));
}
