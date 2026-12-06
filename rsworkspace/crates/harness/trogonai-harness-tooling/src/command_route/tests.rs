use futures_executor::block_on;
use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};
use trogonai_harness_host::memory::{FixedClock, ScriptedPipeline};
use trogonai_harness_host::{ExitStatus, PipelineEvent, PipelineStream};

use super::*;
use crate::command_admission::AdmissionFingerprint;
use crate::direct_execution::Unwatched;

const HOST: TargetOs = TargetOs::MacOs;

fn context(command: &str, background: bool) -> CommandContext {
    CommandContext::new(command, "/tmp", background, HOST)
}

fn direct_authority(context: &CommandContext) -> CommandExecutionAuthority {
    CommandExecutionAuthority::DirectOnly(AdmissionFingerprint::new(context))
}

fn shell_authority(context: &CommandContext, source: ShellAuthorizationSource) -> CommandExecutionAuthority {
    CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(context),
        source,
    }
}

fn route(context: &CommandContext, authority: &CommandExecutionAuthority) -> Result<PreparedCommand, RouteError> {
    prepare_authorized_route(&Tracer::disabled(), context, authority, HOST)
}

#[test]
fn a_direct_only_authority_is_checked_against_the_command_it_was_given_for() {
    let context = context("pwd", false);
    let authority = direct_authority(&context);

    assert_eq!(
        route(&context, &authority).expect("pwd plans directly").kind(),
        RouteKind::DirectReadOnly
    );

    let mut changed = context.clone();
    changed.command = "touch changed".to_owned();
    assert_eq!(route(&changed, &authority), Err(RouteError::CommandAdmissionChanged));
}

#[test]
fn a_command_that_plans_takes_the_narrower_route_whoever_allowed_the_shell() {
    let context = context("pwd", false);

    for source in [
        ShellAuthorizationSource::ConfiguredRule,
        ShellAuthorizationSource::SessionState,
        ShellAuthorizationSource::SessionGrant,
        ShellAuthorizationSource::JsHost,
        ShellAuthorizationSource::InteractiveOnce,
        ShellAuthorizationSource::InteractiveAlways,
        ShellAuthorizationSource::AutoMode,
        ShellAuthorizationSource::AutoClassifier,
        ShellAuthorizationSource::Yolo,
    ] {
        let prepared = route(&context, &shell_authority(&context, source)).expect("pwd plans directly");
        assert_eq!(prepared.kind(), RouteKind::DirectReadOnly, "{source:?}");
    }
}

#[test]
fn a_chosen_shell_is_the_route_even_when_the_command_would_have_planned() {
    for profile in [ShellProfile::Clean, ShellProfile::User] {
        let context = context("ls -l", false).with_environment(CommandEnvironment::shell(profile, "/bin/zsh"));
        let prepared = route(
            &context,
            &shell_authority(&context, ShellAuthorizationSource::InteractiveOnce),
        )
        .expect("a shell route is always available");

        match prepared {
            PreparedCommand::ApprovedShell { reason, .. } => {
                assert_eq!(reason, ApprovalReason::DynamicShell);
            }
            PreparedCommand::DirectReadOnly(_) => {
                panic!("a chosen shell has to carry the command")
            }
        }
    }
}

#[test]
fn a_command_needing_approval_runs_only_where_a_source_vouched_for_the_shell() {
    let context = context("touch created.txt", false);

    assert_eq!(
        route(&context, &direct_authority(&context)),
        Err(RouteError::CommandAdmissionChanged)
    );

    let prepared = route(
        &context,
        &shell_authority(&context, ShellAuthorizationSource::ConfiguredRule),
    )
    .expect("a shell authority carries it");

    assert_eq!(prepared.foreground_result_comparison_limit(1024), 1024);
    match prepared {
        PreparedCommand::ApprovedShell { reason, source, .. } => {
            assert_eq!(reason, ApprovalReason::FilesystemWrite);
            assert_eq!(source, ShellAuthorizationSource::ConfiguredRule);
        }
        PreparedCommand::DirectReadOnly(_) => panic!("a write does not plan directly"),
    }
}

#[test]
fn a_direct_route_answers_with_its_own_ceiling_rather_than_the_shells() {
    let prepared = PreparedCommand::DirectReadOnly(DirectReadOnlyPlan {
        command: String::new(),
        cwd: String::new(),
        stages: Vec::new(),
    });

    assert_eq!(
        prepared.foreground_result_comparison_limit(1),
        DIRECT_OUTPUT_LIMIT_BYTES
    );
}

#[test]
fn anything_the_authority_was_not_given_for_is_refused() {
    let context = context("git status", false);

    let mut elsewhere = context.clone();
    elsewhere.resolved_cwd = "/other".to_owned();
    assert_eq!(
        route(
            &elsewhere,
            &shell_authority(&context, ShellAuthorizationSource::InteractiveOnce)
        ),
        Err(RouteError::CommandAuthorityContextMismatch)
    );

    let mut other_environment = context.clone();
    other_environment.environment = CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh");
    assert_eq!(
        route(
            &other_environment,
            &shell_authority(&context, ShellAuthorizationSource::InteractiveOnce)
        ),
        Err(RouteError::CommandAuthorityContextMismatch)
    );

    assert_eq!(validate_config_context(&context, HOST), Ok(()));
}

#[test]
fn a_request_from_another_machine_is_not_routed_here() {
    let mut context = context("pwd", false);
    context.target_os = TargetOs::Linux;

    assert_eq!(
        route(&context, &direct_authority(&context)),
        Err(RouteError::CommandTargetMismatch)
    );
    assert_eq!(
        validate_config_context(&context, HOST),
        Err(RouteError::CommandTargetMismatch)
    );
}

fn wrote(bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream: PipelineStream::Stdout,
        bytes: bytes.to_vec(),
    }
}

fn ended() -> PipelineEvent {
    PipelineEvent::Ended {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
    }
}

fn settings() -> RouteSettings<'static> {
    RouteSettings::of(HOST)
}

fn ran(
    command_ctx: &CommandContext,
    authority: &CommandExecutionAuthority,
    settings: &RouteSettings<'_>,
    spawn: &ScriptedPipeline,
) -> Result<RoutedCommandResult, RoutedRunError> {
    let clock = FixedClock::new();
    block_on(execute_planned_command(
        command_ctx,
        authority,
        settings,
        &Machine {
            spawn,
            clock: &clock,
            snapshots: None,
        },
        &Tracer::disabled(),
        &mut Unwatched,
    ))
}

#[test]
fn a_command_that_plans_is_run_as_the_plan_rather_than_through_a_shell() {
    let context = context("pwd", false);
    let spawn = ScriptedPipeline::answering(vec![wrote(b"/tmp\n"), ended()]);

    let routed = ran(&context, &direct_authority(&context), &settings(), &spawn).expect("the command ran");

    assert_eq!(routed.route, RouteKind::DirectReadOnly);
    assert_eq!(spawn.started()[0][0].program, "/bin/pwd");
    assert!(routed.result.output.contains("<stdout>\n/tmp\n</stdout>"));
}

#[test]
fn a_command_that_needs_a_shell_is_run_by_one() {
    let context = context("echo hi > out", false);
    let spawn = ScriptedPipeline::answering(vec![wrote(b""), ended()]);

    let routed = ran(
        &context,
        &shell_authority(&context, ShellAuthorizationSource::InteractiveOnce),
        &settings(),
        &spawn,
    )
    .expect("the command ran");

    assert_eq!(routed.route, RouteKind::ApprovedShell);
    assert_eq!(spawn.started()[0][0].program, "sh");
    assert_eq!(spawn.fed(), vec![Some(b"echo hi > out".to_vec())]);
}

#[test]
fn an_authority_that_no_longer_covers_the_command_stops_it_before_anything_runs() {
    let context = context("pwd", false);
    let mut changed = context.clone();
    changed.command = "rm -rf /".to_owned();
    let spawn = ScriptedPipeline::answering(vec![ended()]);

    let refused = ran(&changed, &direct_authority(&context), &settings(), &spawn)
        .expect_err("a changed command is not the one that was approved");

    assert!(matches!(
        refused,
        RoutedRunError::Route(RouteError::CommandAdmissionChanged)
    ));
    assert!(spawn.started().is_empty());
}
