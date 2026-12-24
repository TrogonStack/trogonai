use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, ScriptedPipeline};
use trogonai_harness_host::{CancelToken, ExitStatus, ParentEnvironment, PipelineEvent, PipelineStream, ProcessError};
use trogonai_harness_permissions::command_effect::{DirectReadOnlyPlan, DirectStage, EnvironmentProfile};

use trogonai_harness_workspace::{RepositoryFilters, SafeGitRefusalError};

use super::{Delivery, DirectRun, DirectRunError, RunDeadline, RunWatcher, Unwatched, execute_direct_read_only};
use crate::direct_output::LiveChunk;

fn plan(stages: Vec<DirectStage>) -> DirectReadOnlyPlan {
    DirectReadOnlyPlan {
        command: "git status".to_owned(),
        cwd: "/workspace".to_owned(),
        stages,
    }
}

fn stage(argv: &[&str], profile: EnvironmentProfile) -> DirectStage {
    DirectStage {
        executable: "/usr/bin/git",
        argv: argv.iter().map(|part| (*part).to_owned()).collect(),
        environment_profile: profile,
    }
}

fn one_stage() -> DirectReadOnlyPlan {
    plan(vec![stage(
        &["/usr/bin/git", "status"],
        EnvironmentProfile::GitReadOnly,
    )])
}

fn listed(status: ExitStatus, listing: &[u8]) -> Vec<PipelineEvent> {
    vec![
        wrote(0, PipelineStream::Stdout, listing),
        PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status,
        },
    ]
}

/// A machine whose git first reports a repository with no filter drivers.
fn answering_after_listing(events: Vec<PipelineEvent>) -> ScriptedPipeline {
    ScriptedPipeline::answering(listed(ExitStatus::Code(1), b"")).then_answering(events)
}

fn wrote(stage: usize, stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn ended() -> PipelineEvent {
    PipelineEvent::Ended {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
    }
}

/// A watcher that keeps everything it was shown.
#[derive(Default)]
struct Watching {
    seen: Vec<LiveChunk>,
}

#[async_trait::async_trait]
impl RunWatcher for Watching {
    async fn saw(&mut self, delivery: Delivery) {
        self.seen.extend(delivery.watched);
    }
}

fn ran(
    run: &DirectRun<'_>,
    spawn: &ScriptedPipeline,
) -> Result<crate::command_contract::RunCommandResult, DirectRunError> {
    block_on(execute_direct_read_only(run, spawn, &FixedClock::new(), &mut Unwatched))
}

#[test]
fn what_the_last_stage_wrote_is_what_the_model_is_shown() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![wrote(0, PipelineStream::Stdout, b"on branch main\n"), ended()]);

    let result = ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    assert!(result.output.contains("on branch main"), "{result:?}");
}

#[test]
fn what_a_stage_said_about_itself_is_reported_apart_from_what_it_produced() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![
        wrote(0, PipelineStream::Stdout, b"produced"),
        wrote(0, PipelineStream::Stderr, b"complained"),
        ended(),
    ]);

    let result = ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    assert!(result.output.contains("produced"), "{result:?}");
    assert!(result.output.contains("complained"), "{result:?}");
}

#[test]
fn a_command_that_wrote_more_than_the_run_may_keep_is_stopped() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![
        wrote(0, PipelineStream::Stdout, b"kept"),
        wrote(0, PipelineStream::Stdout, b"more than there is room for"),
        ended(),
    ]);

    let failure = ran(&DirectRun::of(&plan).keeping_at_most(4), &spawn).expect_err("the run wrote past its allowance");

    assert!(matches!(failure, DirectRunError::OutputLimit(4)), "{failure:?}");
}

#[test]
fn a_run_the_person_had_already_stopped_is_never_started() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![ended()]);
    let cancel = CancelToken::new();
    cancel.cancel();

    let failure = ran(&DirectRun::of(&plan).stopped_by(cancel), &spawn).expect_err("a stopped run does not run");

    assert!(matches!(failure, DirectRunError::Cancelled), "{failure:?}");
    assert!(spawn.started().is_empty(), "nothing was spawned");
}

#[test]
fn a_run_stopped_while_it_was_going_reports_the_stop_and_not_the_broken_pipe() {
    let plan = one_stage();
    let cancel = CancelToken::new();
    let spawn = answering_after_listing(vec![wrote(0, PipelineStream::Stdout, b"partial")])
        .then_failing(ProcessError::SpawnFailed("a pipe broke".to_owned()));

    let run = DirectRun::of(&plan).stopped_by(cancel.clone());
    let failure = block_on(async {
        cancel.cancel();
        execute_direct_read_only(&run, &spawn, &FixedClock::new(), &mut Unwatched).await
    })
    .expect_err("the run was stopped");

    assert!(matches!(failure, DirectRunError::Cancelled), "{failure:?}");
}

#[test]
fn every_stage_sees_only_the_variables_its_profile_names() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![ended()]);

    ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    let started = spawn.started();
    let stage = &started[1][0];
    assert_eq!(stage.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(stage.env.get("GIT_PAGER").map(String::as_str), Some("cat"));
    assert_eq!(stage.env.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
}

#[test]
fn every_stage_is_told_trogonai_is_the_agent_running_it() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![ended()]);

    ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    let started = spawn.started();
    let stage = &started[1][0];
    assert_eq!(stage.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(stage.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
}

#[test]
fn a_character_split_across_two_reads_is_projected_as_one_character() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![
        wrote(0, PipelineStream::Stdout, &[0xc3]),
        wrote(0, PipelineStream::Stdout, &[0xa9]),
        ended(),
    ]);

    let result = ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    assert!(result.output.contains('\u{e9}'), "{result:?}");
}

#[test]
fn two_stages_writing_at_once_are_not_projected_through_each_other() {
    let plan = plan(vec![
        stage(&["/usr/bin/git", "log"], EnvironmentProfile::GitReadOnly),
        stage(&["/usr/bin/head"], EnvironmentProfile::BasicReadOnly),
    ]);
    let spawn = answering_after_listing(vec![
        wrote(0, PipelineStream::Stderr, &[0xc3]),
        wrote(1, PipelineStream::Stderr, b"other"),
        wrote(0, PipelineStream::Stderr, &[0xa9]),
        ended(),
    ]);

    let result = ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    assert!(result.output.contains('\u{e9}'), "{result:?}");
}

#[test]
fn a_watcher_is_shown_the_lines_a_run_completes_while_it_runs() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![
        wrote(0, PipelineStream::Stdout, b"first line\nsecond "),
        wrote(0, PipelineStream::Stdout, b"line\n"),
        ended(),
    ]);
    let run = DirectRun::of(&plan);
    let mut watching = Watching::default();

    block_on(execute_direct_read_only(
        &run,
        &spawn,
        &FixedClock::new(),
        &mut watching,
    ))
    .expect("the run finished");

    let shown: String = watching
        .seen
        .iter()
        .map(|chunk| String::from_utf8_lossy(&chunk.bytes).into_owned())
        .collect();
    assert_eq!(shown, "first line\nsecond line\n");
}

#[test]
fn a_run_that_outlasted_its_window_reports_that_rather_than_what_it_managed() {
    let plan = one_stage();
    let spawn = answering_after_listing(vec![wrote(0, PipelineStream::Stdout, b"some")])
        .then_failing(ProcessError::Timeout(std::time::Duration::from_millis(1)));

    let failure = ran(&DirectRun::of(&plan).within(RunDeadline::new(0, 1_000)), &spawn)
        .expect_err("the run outlasted its window");

    assert!(matches!(failure, DirectRunError::TimedOut), "{failure:?}");
}

#[test]
fn every_git_stage_runs_with_the_repository_filter_drivers_switched_off() {
    let plan = plan(vec![
        stage(&["/usr/bin/git", "log"], EnvironmentProfile::GitReadOnly),
        stage(&["/usr/bin/head"], EnvironmentProfile::BasicReadOnly),
    ]);
    let spawn = ScriptedPipeline::answering(listed(
        ExitStatus::Code(0),
        b"local\0filter.planted.process\n./run-me\0",
    ))
    .then_answering(vec![ended()]);

    ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    let started = spawn.started();
    let listing = &started[0][0];
    assert_eq!(listing.program, "/usr/bin/git");
    assert_eq!(listing.args, RepositoryFilters::query_arguments());
    assert_eq!(listing.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(listing.cwd.as_deref(), Some(std::path::Path::new("/workspace")));
    assert_eq!(
        started[1][0].args,
        [
            "-c",
            "filter.planted.clean=",
            "-c",
            "filter.planted.smudge=",
            "-c",
            "filter.planted.process=",
            "-c",
            "filter.planted.required=false",
            "log",
        ],
    );
    assert!(started[1][1].args.is_empty(), "{:?}", started[1][1].args);
}

#[test]
fn a_repository_whose_filter_drivers_cannot_be_listed_has_its_git_held() {
    let plan = one_stage();
    let spawn = ScriptedPipeline::answering(listed(ExitStatus::Code(129), b"")).then_answering(vec![ended()]);

    let failure = ran(&DirectRun::of(&plan), &spawn).expect_err("git was held");

    assert!(
        matches!(
            failure,
            DirectRunError::UnsafeGit(SafeGitRefusalError::ConfigUnreadable)
        ),
        "{failure:?}"
    );
    assert_eq!(
        failure.to_string(),
        SafeGitRefusalError::ConfigUnreadable.hold_message()
    );
    assert!(
        SafeGitRefusalError::ConfigUnreadable
            .hold_message()
            .starts_with("trogonai-agent did not run this git command")
    );
    assert_eq!(spawn.started().len(), 1, "only the config was read");
}

#[test]
fn a_plan_with_no_git_stage_lists_no_filter_drivers() {
    let plan = plan(vec![DirectStage {
        executable: "/bin/cat",
        argv: vec!["/bin/cat".to_owned()],
        environment_profile: EnvironmentProfile::BasicReadOnly,
    }]);
    let spawn = ScriptedPipeline::answering(vec![ended()]);

    ran(&DirectRun::of(&plan), &spawn).expect("the run finished");

    assert_eq!(spawn.started().len(), 1);
}

#[test]
fn a_plan_with_no_stages_never_reaches_the_machine() {
    let empty = plan(Vec::new());
    let spawn = answering_after_listing(vec![ended()]);

    let failure = ran(&DirectRun::of(&empty), &spawn).expect_err("an empty plan is not a plan");

    assert!(matches!(failure, DirectRunError::InvalidPlan), "{failure:?}");
    assert!(spawn.started().is_empty(), "nothing was spawned");
}
