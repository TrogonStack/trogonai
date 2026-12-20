//! What a search may read is decided before it reads: an approval binds the
//! root it was asked about, and a deny below that root still holds.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{
    DenialReason, PermissionAction, PermissionDecision, PermissionGate, PermissionMode, ToolAdvertisement, ToolContext,
    ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{FileSystem, FsError, OpenedRegularFile};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_permissions::prompter::{PromptFailed, Prompter};
use trogonai_harness_permissions::request::PermissionRequest;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet, RuleGate};
use trogonai_harness_text::FileReview;
use trogonai_harness_tooling::command_admission::{
    HumanApprovalProvenance, PermissionOutcome, PermissionRequirement, ToolExecutionAuthority,
};
use trogonai_harness_tooling::{
    CallJudgement, CommandHost, DispatchOutcome, Dispatcher, NoDynamicTools, permission_outcome_asking,
};
use trogonai_harness_types::{ToolCall, ToolName, ToolStatus};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

use super::support::{Fixture, ReadHook, WORKSPACE};

// The component discloses a file left out by read authorization as it does
// any other gap: the page says it may be incomplete.
const INCOMPLETE: &str = "results may be incomplete";

fn rules(files: &MemoryFileSystem, rules: Vec<PermissionRule>) -> RuleGate {
    RuleGate::new(PermissionRuleSet::new(rules)).with_resolver(Arc::new(WorkspaceTargets::new(PathResolver::new(
        Arc::new(files.clone()),
    ))))
}

fn ask_with_private_deny() -> Vec<PermissionRule> {
    vec![
        PermissionRule::new("grep_files", "*", PermissionAction::Ask),
        PermissionRule::new("grep_files", "/w/pkg/private/**", PermissionAction::Deny),
    ]
}

/// Answers Once, after swapping `/w/pkg` for `/w/replacement` when `swap`.
struct Answer {
    files: MemoryFileSystem,
    swap: bool,
    asked: AtomicUsize,
    retained: Mutex<SessionGrants>,
}

#[async_trait(?Send)]
impl Prompter for Answer {
    async fn request(
        &self,
        _: PermissionRequest,
        _: &ToolCall,
        _: Option<&FileReview<'_>>,
        grants: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        assert_eq!(
            grants,
            [SessionGrant::exact("grep", "/w/pkg")],
            "the offer describes exactly the held search root"
        );
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.swap {
            self.files
                .rename(Path::new("/w/pkg"), Path::new("/w/approved-original"))
                .await
                .unwrap();
            self.files
                .rename(Path::new("/w/replacement"), Path::new("/w/pkg"))
                .await
                .unwrap();
        }
        Ok(PromptResponse::new(PromptAnswer::Once, None))
    }

    async fn retain_grant(&self, grant: &SessionGrant) -> Result<bool, PromptFailed> {
        self.retained.lock().unwrap().allow(grant.clone());
        Ok(true)
    }
}

/// The rules, except that the one call the prompt approved is allowed, as a
/// front end allows the call a person just answered Once for.
struct OnceGate {
    rules: RuleGate,
    call: ToolCall,
    arguments: serde_json::Value,
}

impl ToolAdvertisement for OnceGate {}

#[async_trait]
impl PermissionGate for OnceGate {
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        requires: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        let decision = self.rules.evaluate(spec, requires, arguments, context).await;
        if matches!(decision, PermissionDecision::Ask { .. })
            && self.call.id == context.call_id
            && self.call.name == spec.name
            && self.arguments == *arguments
        {
            PermissionDecision::allow("the observed prompt approved this exact call")
        } else {
            decision
        }
    }

    fn resolved_read(
        &self,
        spec: &ToolSpec,
        target: &trogonai_harness_contracts::permission::ResolvedReadTarget,
        context: &ToolContext,
    ) -> trogonai_harness_contracts::permission::ResolvedReadDecision {
        self.rules.resolved_read(spec, target, context)
    }
}

/// Asks a person about a grep of `pkg` through the real prompting rung, has
/// them answer Once, and runs the call under the authority that answer gave.
fn approved_search(files: MemoryFileSystem, swap: bool) -> DispatchOutcome {
    let fixture = Fixture::new(files.clone());
    let registry = fixture.registry("grep_files");
    let context = ToolContext {
        mode: PermissionMode::Ask,
        ..fixture.context()
    };
    let root = WorkspaceRoot::new(WORKSPACE).unwrap();
    let resolver = PathResolver::new(Arc::new(files.clone()));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone())));
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::Linux,
        login_shell: None,
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let arguments = json!({"pattern":"needle", "path":"pkg", "context_lines":1});
    let call = ToolCall::local(
        context.call_id.clone(),
        ToolName::new("grep_files").unwrap(),
        arguments.to_string(),
    );
    let prompt = Answer {
        files: files.clone(),
        swap,
        asked: AtomicUsize::new(0),
        retained: Mutex::new(SessionGrants::new()),
    };
    let settled = PermissionOutcome::Refused {
        denial: DenialReason::PermissionRequired,
        requirement: Some(PermissionRequirement::ConfiguredRule),
        tool_failure: None,
        feedback: None,
        auto_review: None,
        rule: None,
    };
    let outcome = block_on(permission_outcome_asking(
        settled,
        &judgement,
        Some(&prompt),
        &call,
        &arguments,
        1,
        None,
    ))
    .unwrap();
    assert_eq!(prompt.asked.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
    let retained = prompt.retained.lock().unwrap().clone();
    assert!(retained.is_empty(), "Once must not retain an offered grant");
    let PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::ScopedRead(authority),
        ..
    } = outcome
    else {
        panic!("the real prompting rung did not retain the read root");
    };
    let tool = registry
        .get(&call.name)
        .unwrap()
        .with_execution_authority(&authority)
        .expect("the component takes the approved read authority");
    let gate = rules(&files, ask_with_private_deny()).with_grants(retained);
    assert!(
        matches!(
            block_on(gate.evaluate(tool.spec(), tool.requires_approval(), &arguments, &context)),
            PermissionDecision::Ask { .. }
        ),
        "the root still requires approval after Once"
    );
    let gate = OnceGate {
        rules: gate,
        call: call.clone(),
        arguments,
    };
    let dispatcher = Dispatcher::new(registry, Arc::new(gate));
    let invocation = fixture.invocation(&call);
    block_on(dispatcher.dispatch_tool_with_invocation(&call, &context, tool.as_ref(), Some(invocation)))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_once_approval_reads_descendants_but_a_target_deny_still_holds() {
    let files = MemoryFileSystem::new()
        .with_file("/w/pkg/local.txt", "before\nneedle approved descendant\nafter\n")
        .with_file("/w/pkg/private/secret.txt", "needle forbidden subtree\n")
        .with_file("/w/outside/secret.txt", "needle unapproved link\n")
        .with_link("/w/pkg/alias.txt", "/w/outside/secret.txt");
    let result = approved_search(files, false);
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result.content.contains("needle approved descendant"),
        "{}",
        result.content
    );
    assert!(result.content.contains("before") && result.content.contains("after"));
    assert!(!result.content.contains("forbidden subtree"), "{}", result.content);
    assert!(!result.content.contains("unapproved link"), "{}", result.content);
    assert!(result.content.contains(INCOMPLETE), "{}", result.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn swapping_the_root_while_the_prompt_waits_cannot_widen_a_once_approval() {
    let files = MemoryFileSystem::new()
        .with_file("/w/pkg/original.txt", "needle original scope\n")
        .with_file("/w/replacement/secret.txt", "needle substituted scope\n");
    let result = approved_search(files, true);
    // The root the approval held is gone, and the one now at its path was never
    // approved: neither is read, and the call is refused rather than answered
    // with an empty page that reads as "nothing matches".
    assert_eq!(result.status, ToolStatus::Denied, "{}", result.content);
    assert!(!result.content.contains(INCOMPLETE), "{}", result.content);
    assert!(!result.content.contains("substituted scope"));
    assert!(!result.content.contains("original scope"));
}

/// Allows every call and knows nothing of resolved reads: a gate written
/// before searches asked about each file.
struct AllowWithoutResolvedRead;

impl ToolAdvertisement for AllowWithoutResolvedRead {}

#[async_trait]
impl PermissionGate for AllowWithoutResolvedRead {
    async fn evaluate(&self, _: &ToolSpec, _: bool, _: &serde_json::Value, _: &ToolContext) -> PermissionDecision {
        PermissionDecision::allow("this gate only understands the call as a whole")
    }
}

/// Counts any content read, and refuses it. Counting rather than panicking,
/// because the read happens on the search's own thread, where a panic would
/// surface as a failed search rather than a failed test.
#[derive(Default)]
struct RefuseContent {
    reads: AtomicUsize,
}

#[async_trait]
impl ReadHook for RefuseContent {
    async fn range(&self, _: &dyn OpenedRegularFile, path: &Path, _: u64, _: usize) -> Result<Vec<u8>, FsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }

    async fn prefix(&self, _: &dyn OpenedRegularFile, path: &Path, _: usize) -> Result<Vec<u8>, FsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_gate_without_resolved_reads_refuses_before_reading_any_content() {
    let files = MemoryFileSystem::new().with_file("/w/target.txt", "needle unsupported gate secret\n");
    let hook = Arc::new(RefuseContent::default());
    let result = Fixture::new(files)
        .observed(hook.clone())
        .gated(Arc::new(AllowWithoutResolvedRead), PermissionMode::Ask)
        .run("grep_files", json!({"pattern":"needle", "context_lines":1}));
    // The gate cannot say whether a file may be read, so no file is: the call
    // fails rather than standing as an empty page that reads as a negative.
    assert_eq!(hook.reads.load(Ordering::SeqCst), 0, "{}", result.content);
    assert_eq!(result.status, ToolStatus::Error, "{}", result.content);
    assert!(
        result.content.contains("read policy is unavailable"),
        "{}",
        result.content
    );
    assert!(!result.content.contains(INCOMPLETE), "{}", result.content);
    assert!(!result.content.contains("unsupported gate secret"));
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_exact_root_grant_keeps_descendants_searchable_without_overriding_a_deny() {
    let files = MemoryFileSystem::new()
        .with_file("/w/pkg/local.txt", "before\nneedle remembered root descendant\nafter\n")
        .with_file("/w/pkg/private/secret.txt", "needle forbidden remembered subtree\n");
    let name = ToolName::new("grep_files").unwrap();
    let mut grants = SessionGrants::new();
    grants.allow_call(&name, "/w/pkg");
    assert!(grants.allows(&name, "/w/pkg"));
    assert!(!grants.allows(&name, "/w/pkg/local.txt"));
    let gate = rules(&files, ask_with_private_deny()).with_grants(grants);
    let result = Fixture::new(files).gated(Arc::new(gate), PermissionMode::Ask).run(
        "grep_files",
        json!({"pattern":"needle", "path":"pkg", "context_lines":1}),
    );
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result
            .content
            .contains("pkg/local.txt:2: needle remembered root descendant"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("before") && result.content.contains("after"),
        "{}",
        result.content
    );
    assert!(!result.content.contains("forbidden remembered subtree"));
    assert!(result.content.contains(INCOMPLETE), "{}", result.content);
}

fn denied_everywhere(mode: PermissionMode) -> DispatchOutcome {
    let files = MemoryFileSystem::new()
        .with_file("/w/pkg/local.txt", "needle declared full access local\n")
        .with_file("/w/pkg/actual.txt", "needle declared full access linked\n")
        .with_link("/w/pkg/alias.txt", "/w/pkg/actual.txt");
    let gate = rules(
        &files,
        vec![PermissionRule::new("grep_files", "*", PermissionAction::Deny)],
    );
    Fixture::new(files)
        .gated(Arc::new(gate), mode)
        .run("grep_files", json!({"pattern":"needle", "path":"pkg"}))
}

// Yolo is full access by the person's own choice: a configured deny does not
// apply to it, so nothing is left out file by file either. A linked file is
// shown under whichever name reaches it; what matters is that its text is.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_yolo_search_bypasses_configured_rules_and_omits_no_file() {
    let result = denied_everywhere(PermissionMode::Yolo);
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result
            .content
            .contains("pkg/local.txt:1: needle declared full access local"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("needle declared full access linked"),
        "{}",
        result.content
    );
    assert!(!result.content.contains(INCOMPLETE), "{}", result.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn ask_and_auto_searches_refuse_the_same_configured_deny() {
    for mode in [PermissionMode::Ask, PermissionMode::Auto] {
        let result = denied_everywhere(mode);
        assert_eq!(result.status, ToolStatus::Denied, "{mode:?}: {}", result.content);
        assert!(!result.content.contains("declared full access"));
    }
}
