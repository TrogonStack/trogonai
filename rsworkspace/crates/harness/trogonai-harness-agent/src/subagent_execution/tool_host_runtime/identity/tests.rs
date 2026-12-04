use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_mcp::access_policy::View;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_subagent::approval_registry::RelationshipRegistration;
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput, HostResolveError, HostResolver};
use trogonai_harness_subagent::command::RelationshipAction;
use trogonai_harness_subagent::communication::{DeliveryContent, RelationshipApproval};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::operation::OperationIdentitySource;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::operation::{BoundOperationId, OperationSource};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile, SessionId, ToolName};

use crate::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;

use super::*;

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";
const ROOT: &str = "root-session";
const CHILD: &str = "child-session";
const OTHER_ROOT: &str = "other-root-session";

struct SameEntropy;

impl Entropy for SameEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

struct AlwaysAuthorized;

impl HostResolver for AlwaysAuthorized {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: vec![ToolName::new("run_command").expect("a tool name")],
            integrations: Vec::new(),
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            permission_state: SessionPermissions::new(),
            mcp_view: None::<View>,
        }))
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("rust/test1").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SameEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
    store: SessionStore,
}

impl Harness {
    fn holding(names: &[&str]) -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
        home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
        let root = block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable))
            .expect("a root under a fresh home");
        let harness = Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: SameEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
            store: SessionStore::new(
                root,
                WorkspaceRoot::new(PROJECT).expect("an absolute root"),
                Arc::new(Settings),
            ),
        };
        for name in names {
            let started = block_on(start_writable_session(
                &harness.store,
                DurableSessionState::new(
                    session(name),
                    WorkspaceRoot::new(PROJECT).expect("an absolute root"),
                    UnixMillis::new(1),
                    preferences(),
                ),
                &SessionLogOptions::default(),
                harness.commit_wait(),
                &harness.host(),
            ))
            .expect("a fresh session");
            drop(started);
        }
        harness
    }

    fn commit_wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: std::time::Duration::from_millis(2000),
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        }
    }

    fn child_session_start(&self) -> ChildSessionStart {
        ChildSessionStart {
            options: SessionLogOptions::default(),
            wait: self.commit_wait(),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// Takes an issuance from the root and names the operation it stands for.
fn issue(runtime: &Runtime<'_>, invocation_id: &str) -> OperationId {
    let epoch = block_on(runtime.issue_operation_identity(invocation_id, OperationIdentitySource::Model))
        .expect("an issuance the root's record gave out");
    OperationId::new(BoundOperationId::issued(invocation_id, OperationSource::Model, epoch).to_string())
        .expect("an operation id trogonai issued itself")
}

/// Puts a relationship approval in front of the runtime, waiting on an answer.
fn ask(
    runtime: &mut Runtime<'_>,
    request_id: &OperationId,
    child_id: &SessionId,
    root_id: &SessionId,
    operation_id: &OperationId,
) {
    block_on(
        runtime.approvals.register_relationship(
            runtime.host.tracer,
            RelationshipRegistration {
                stable_request_id: request_id.clone(),
                child_id: child_id.clone(),
                root_id: root_id.clone(),
                relationship: RelationshipApproval::new(
                    RelationshipAction::Attach,
                    session(ROOT),
                    operation_id.clone(),
                )
                .expect("a change somebody can approve"),
                label: DeliveryContent::new("attach the child").expect("a label that fits"),
                operation_identity_admitted: true,
                timestamp_ms: UnixMillis::new(2),
            },
        ),
    )
    .expect("an approval the record takes");
}

fn answer(request_id: &OperationId, decision: PromptAnswer) -> ApprovalResolveOptions {
    ApprovalResolveOptions {
        request_id: request_id.clone(),
        child_id: session(CHILD),
        decision,
        feedback: None,
        timestamp_ms: UnixMillis::new(3),
    }
}

#[test]
fn a_denied_answer_retires_the_operation_it_was_asked_under() {
    let harness = Harness::holding(&[ROOT, CHILD]);
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let mut runtime = Runtime::new(&harness.store, &host, session(ROOT), &authority, &start);

    let request_id = issue(&runtime, "call-deny");
    ask(&mut runtime, &request_id, &session(CHILD), &session(ROOT), &request_id);
    assert!(
        block_on(runtime.operation_identity_outstanding(&request_id)).expect("a record that answers"),
        "the issuance is outstanding before the answer arrives"
    );

    let resolved = block_on(runtime.resolve_approval(&answer(&request_id, PromptAnswer::Deny)))
        .expect("an answer the registry took");

    assert_eq!(resolved, ResolveResult::Accepted);
    assert!(
        !block_on(runtime.operation_identity_outstanding(&request_id)).expect("a record that answers"),
        "a refused operation is finished, so its issuance must not still be held"
    );
}

#[test]
fn an_allowed_relationship_approval_applies_the_change_and_then_retires_the_issuance() {
    let harness = Harness::holding(&[ROOT, CHILD]);
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let mut runtime = Runtime::new(&harness.store, &host, session(ROOT), &authority, &start);

    let request_id = issue(&runtime, "call-allow");
    ask(&mut runtime, &request_id, &session(CHILD), &session(ROOT), &request_id);

    let applied = block_on(runtime.resolve_approval(&answer(&request_id, PromptAnswer::Once)))
        .expect("a change the approval allowed");

    assert_eq!(applied, ResolveResult::Accepted);
    assert!(
        block_on(runtime.is_attached(&session(ROOT), &session(CHILD))),
        "an allowed attach has to actually move the child"
    );
    assert!(
        !block_on(runtime.operation_identity_outstanding(&request_id)).expect("a record that answers"),
        "the change ran, so the issuance it ran under is spent"
    );
}

#[test]
fn a_continuation_that_answers_for_another_root_is_settled_without_being_applied() {
    let harness = Harness::holding(&[ROOT, CHILD, OTHER_ROOT]);
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let mut runtime = Runtime::new(&harness.store, &host, session(OTHER_ROOT), &authority, &start);

    let request_id = issue(&runtime, "call-other-root");
    ask(&mut runtime, &request_id, &session(CHILD), &session(ROOT), &request_id);

    let settled = block_on(runtime.resolve_approval(&answer(&request_id, PromptAnswer::Once)))
        .expect_err("a continuation this host does not answer for");

    assert_eq!(settled, RegistryError::StaleRequest);
    assert!(
        !block_on(runtime.is_attached(&session(ROOT), &session(CHILD))),
        "a continuation that was never this host's must not move a child"
    );
    assert!(
        !block_on(runtime.operation_identity_outstanding(&request_id)).expect("a record that answers"),
        "a continuation that can never apply must not leave its issuance held"
    );
}

#[test]
fn an_answer_to_an_approval_nobody_is_holding_is_refused_without_retiring_anything() {
    let harness = Harness::holding(&[ROOT, CHILD]);
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = Runtime::new(&harness.store, &host, session(ROOT), &authority, &start);

    let request_id = issue(&runtime, "call-unknown");

    let refused =
        block_on(runtime.resolve_approval(&answer(&request_id, PromptAnswer::Deny))).expect_err("an answer to nothing");

    assert_eq!(refused, RegistryError::RequestNotFound);
    assert!(
        block_on(runtime.operation_identity_outstanding(&request_id)).expect("a record that answers"),
        "an operation the registry has merely lost track of is still live"
    );
}
