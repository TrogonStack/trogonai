use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::Options as LogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::command::{
    CommandInput, CreateCommand, CreateInput, InspectInput, InspectSection, InspectWaitInput, InspectWaitUntil,
    MessageInput, MessageSendInput, RelationshipAction,
};
use trogonai_harness_subagent::configuration::Configuration;
use trogonai_harness_subagent::execution::preferences::TurnPreferences;
use trogonai_harness_subagent::lifecycle::Mode;
use trogonai_harness_subagent::limits::MAX_ROOT_USER_EVIDENCE_BYTES;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_subagent::name::SubagentName;
use trogonai_harness_subagent::operation::OperationIdentitySource;
use trogonai_harness_subagent::tool_host::options::{Defaults, ExecuteOptions, HumanCommandOptions};
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::operation::{BoundOperationId, OperationSource};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile, ToolCallId};

use crate::subagent_execution::tool_host_runtime::harness::{
    CapturedHost, RefusingServices, access, offered_names, resume, shipped_tools_of_every_risk,
};
use crate::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;

use super::*;

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";
const ROOT: &str = "root-session";

struct NoEntropy;

impl Entropy for NoEntropy {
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

struct NoHostAuthority;

impl HostResolver for NoHostAuthority {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Err(HostResolveError::Unavailable)
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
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

    fn child_session_start(&self) -> ChildSessionStart {
        ChildSessionStart {
            options: LogOptions::default(),
            wait: HeldCommitWait {
                within: Duration::from_millis(2000),
                clock: Arc::clone(&self.clock),
                timer: Arc::clone(&self.timer),
                cancel: self.cancel.clone(),
            },
        }
    }
}

fn store_holding(names: &[&str], harness: &Harness) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root =
        block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable)).expect("a root under a fresh home");
    let store = SessionStore::new(
        root,
        WorkspaceRoot::new(PROJECT).expect("an absolute root"),
        Arc::new(Settings),
    );
    for name in names {
        let started = block_on(start_writable_session(
            &store,
            DurableSessionState::new(
                SessionId::new(*name).expect("a session id"),
                WorkspaceRoot::new(PROJECT).expect("an absolute root"),
                UnixMillis::new(1),
                preferences(),
            ),
            &LogOptions::default(),
            harness.child_session_start().wait,
            &harness.host(),
        ))
        .expect("a fresh session");
        drop(started);
    }
    store
}

fn root_id() -> SessionId {
    SessionId::new(ROOT).expect("a session id")
}

fn runtime<'call>(
    sessions: &'call SessionStore,
    host: &'call SessionHost<'call>,
    start: &'call ChildSessionStart,
) -> Runtime<'call> {
    Runtime::new(sessions, host, root_id(), &NoHostAuthority, start)
}

async fn reserve_identity(runtime: &Runtime<'_>, invocation_id: &str) -> OperationId {
    let epoch = runtime
        .issue_operation_identity(invocation_id, OperationIdentitySource::Model)
        .await
        .expect("the root's own record can take a reservation");
    OperationId::new(BoundOperationId::issued(invocation_id, OperationSource::Model, epoch).to_string())
        .expect("an operation id trogonai issued itself")
}

#[test]
fn a_retryable_adapter_failure_keeps_the_identity_it_was_reserved_under() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let operation_id = block_on(reserve_identity(&runtime, "call-retryable"));

    let outcome = ModelCommandOutcome::AdapterFailure {
        child_id: None,
        code: "provider_failed",
        retryable: true,
    };
    let outcome = block_on(runtime.finish_model_outcome(&operation_id, outcome));

    assert!(matches!(
        outcome,
        ModelCommandOutcome::AdapterFailure { retryable: true, .. }
    ));
    assert!(
        block_on(runtime.operation_identity_outstanding(&operation_id)).expect("the record is still there to ask"),
        "a retryable failure retains the reservation for the next attempt"
    );
}

#[test]
fn a_stable_adapter_failure_retires_the_identity_it_was_reserved_under() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let operation_id = block_on(reserve_identity(&runtime, "call-stable"));

    let outcome = ModelCommandOutcome::AdapterFailure {
        child_id: None,
        code: "invalid_state",
        retryable: false,
    };
    block_on(runtime.finish_model_outcome(&operation_id, outcome));

    assert!(
        !block_on(runtime.operation_identity_outstanding(&operation_id)).expect("the record is still there to ask"),
        "a failure nothing would retry has nothing left to replay"
    );
}

#[test]
fn a_relationship_approval_outcome_retains_the_identity_pending_an_answer() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let operation_id = block_on(reserve_identity(&runtime, "call-approval"));

    let outcome = ModelCommandOutcome::RelationshipApproval(RelationshipCommand {
        action: RelationshipAction::Detach,
        id: root_id(),
        parent_id: None,
    });
    block_on(runtime.finish_model_outcome(&operation_id, outcome));

    assert!(
        block_on(runtime.operation_identity_outstanding(&operation_id)).expect("the record is still there to ask"),
        "an outcome still waiting on a human is not one to replay from scratch"
    );
}

#[test]
fn a_stable_manager_failure_retires_the_identity_it_was_reserved_under() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let operation_id = block_on(reserve_identity(&runtime, "call-manager-stable"));

    let outcome = ModelCommandOutcome::Result(Err(Failure::execute(FailureCode::SessionNotFound)));
    block_on(runtime.finish_model_outcome(&operation_id, outcome));

    assert!(
        !block_on(runtime.operation_identity_outstanding(&operation_id)).expect("the record is still there to ask")
    );
}

#[test]
fn capture_admission_refuses_when_the_childs_authority_cannot_be_resolved() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);

    let request = CaptureRequest {
        child_id: SessionId::new("no-such-child").expect("a session id"),
        parent_id: root_id(),
        source_id: root_id(),
        configuration: Configuration::new(SubagentName::new("scout").expect("a subagent name")),
        preferences: TurnPreferences {
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("session/default").expect("a model name"),
            effort: ReasoningEffort::Auto,
        },
    };

    let refused = block_on(runtime.capture_admission(&request))
        .expect_err("nothing resolves this host's authority in this harness");

    assert_eq!(refused, ServiceError::AdmissionFailed);
}

fn defaults() -> Defaults {
    Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
        conversation_language: ConversationLanguage::default(),
    }
}

fn execute_options(caller_id: SessionId, invocation_id: &str, timestamp_ms: i64) -> ExecuteOptions<'static> {
    ExecuteOptions {
        caller_id,
        invocation_id: ToolCallId::new(invocation_id).expect("a tool call id"),
        parent_permission_mode: PermissionMode::Yolo,
        root_user_intent_context: None,
        root_user_evidence: None,
        defaults: defaults(),
        max_result_bytes: 1 << 20,
        timestamp_ms: UnixMillis::new(timestamp_ms),
        relationship_approval_id: None,
        identity_epoch: None,
        progress: None,
        model_override_resolver: Box::new(
            trogonai_harness_subagent::tool_host::options::CatalogSnapshotResolver::none(),
        ),
    }
}

fn human_command_options(invocation_id: &str, timestamp_ms: i64) -> HumanCommandOptions {
    HumanCommandOptions {
        invocation_id: ToolCallId::new(invocation_id).expect("a tool call id"),
        defaults: defaults(),
        expected_generation: None,
        timestamp_ms: UnixMillis::new(timestamp_ms),
        identity_epoch: None,
    }
}

#[test]
fn creating_a_child_with_a_prompt_wakes_it() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut context = Context::new(root_id(), UnixMillis::new(100));
    context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));

    let create = CreateCommand::validated(CreateInput {
        name: Some("scout".to_owned()),
        mode: Some(Mode::OneOff),
        prompt: Some("do the thing".to_owned()),
        ..CreateInput::default()
    })
    .expect("a create trogonai just built");

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);
    let outcome = block_on(runtime.execute_authorized_command(
        &mut owner,
        &access,
        Command::Create(create),
        context,
        &defaults(),
    ))
    .expect("a create under a root the store holds");

    let Execution::Receipt(receipt) = outcome else {
        panic!("a create that lands answers with a receipt")
    };
    let slot = owner
        .find_slot(&receipt.target_id)
        .expect("a create carrying a prompt wakes the child it just made");
    assert!(
        !slot.retry_interrupted,
        "the child it just made is woken fresh, not as a retry"
    );
}

#[test]
fn a_message_send_that_lands_wakes_the_child_it_landed_on() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                prompt: Some("do the thing".to_owned()),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let mut send_context = Context::new(root_id(), UnixMillis::new(200));
    send_context.operation_id = Some(OperationId::new("send-1").expect("an operation name"));
    let send = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: "read this".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);
    let landed = block_on(runtime.execute_authorized_command(&mut owner, &access, send, send_context, &defaults()))
        .expect("a send to a persistent child of the root");

    assert!(
        matches!(landed, Execution::Receipt(_)),
        "a send that the manager applied answers with a receipt"
    );
    let slot = owner
        .find_slot(&child_id)
        .expect("the child the send landed on holds a slot");
    assert!(
        !slot.retry_interrupted,
        "the child is woken once, and not as a retry, because nothing was interrupted"
    );
}

#[test]
fn a_model_inspection_of_a_child_the_root_holds_answers_without_identity() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let mut command = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(child_id.as_str().to_owned()),
            sections: vec![InspectSection::Status],
            cursor: None,
            limit: None,
            wait: None,
        }),
        ..CommandInput::default()
    })
    .expect("an inspect trogonai just built");

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut command,
        execute_options(root_id(), "inspect-1", 200),
    ));

    assert!(
        envelope.contains("\"ok\":true"),
        "an inspection of a child the root attached answers as reached: {envelope}"
    );
}

#[test]
fn a_model_message_send_that_lands_encodes_a_reached_envelope() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let mut command = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: "read this".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut command,
        execute_options(root_id(), "send-1", 200),
    ));

    assert!(
        envelope.contains("\"ok\":true"),
        "a send the manager applied encodes a reached envelope: {envelope}"
    );
    let slot = owner
        .find_slot(&child_id)
        .expect("the child the send landed on holds a slot");
    assert!(
        !slot.retry_interrupted,
        "the child is woken once, and not as a retry, because nothing was interrupted"
    );
}

#[test]
fn a_human_inspection_of_a_child_not_attached_under_the_root_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT, "stray"], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let mut command = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some("stray".to_owned()),
            sections: vec![InspectSection::Status],
            cursor: None,
            limit: None,
            wait: None,
        }),
        ..CommandInput::default()
    })
    .expect("an inspect trogonai just built");

    let refused = block_on(runtime.execute_human_command(
        &mut owner,
        &access,
        &mut command,
        human_command_options("inspect-1", 100),
    ))
    .expect_err("a session the root never attached is not one it can inspect");

    assert_eq!(refused.code, FailureCode::ChildUnavailable);
}

#[test]
fn a_human_message_send_that_lands_wakes_the_child_it_landed_on() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                prompt: Some("do the thing".to_owned()),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let mut command = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: "read this".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");

    let landed = block_on(runtime.execute_human_command(
        &mut owner,
        &access,
        &mut command,
        human_command_options("send-1", 200),
    ))
    .expect("a human send to a persistent child of the root");

    assert!(
        matches!(landed, Execution::Receipt(_)),
        "a send that the manager applied answers with a receipt"
    );
    let slot = owner
        .find_slot(&child_id)
        .expect("the child the send landed on holds a slot");
    assert!(
        !slot.retry_interrupted,
        "the child is woken once, and not as a retry, because nothing was interrupted"
    );
}

#[test]
fn a_human_message_over_the_root_user_evidence_cap_lands_without_evidence() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let oversized = "x".repeat(MAX_ROOT_USER_EVIDENCE_BYTES + 1);
    let mut send = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: oversized,
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");

    let landed =
        block_on(runtime.execute_human_command(&mut owner, &access, &mut send, human_command_options("send-1", 200)))
            .expect("a human send one byte over the cap still reaches the child");

    assert!(
        matches!(landed, Execution::Receipt(_)),
        "an oversized evidence payload is omitted without refusing the send"
    );

    let mut inspect = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(child_id.as_str().to_owned()),
            sections: vec![InspectSection::Messages],
            cursor: None,
            limit: None,
            wait: None,
        }),
        ..CommandInput::default()
    })
    .expect("an inspect trogonai just built");

    let inspected = block_on(runtime.execute_human_command(
        &mut owner,
        &access,
        &mut inspect,
        human_command_options("inspect-1", 300),
    ))
    .expect("a human inspection of a child the root holds");
    let Execution::Inspection(inspection) = inspected else {
        panic!("an inspection answers with an inspection")
    };
    let queued = inspection.messages.last().expect("the oversized send is still queued");

    assert!(
        queued.root_user_evidence.is_none(),
        "a message over MAX_ROOT_USER_EVIDENCE_BYTES retains incomplete evidence with no payload"
    );
}

#[test]
fn an_inspect_wait_that_never_settles_times_out_with_the_latest_status() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("timeout-worker".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    // Queued through `execute` itself, the same way the child was
    // created without a prompt: the runtime's one-time restart
    // reconciliation runs first against an empty queue here, rather than
    // mistaking this send for stale work a crash left behind, so the
    // child is genuinely still queued, not already interrupted, when the
    // wait below begins.
    let mut send = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: "remain active past the bounded wait".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");
    let sent = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut send,
        execute_options(root_id(), "send-1", 150),
    ));
    assert!(
        sent.contains("\"ok\":true"),
        "the queued send lands before the wait begins: {sent}"
    );

    let mut inspect = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(child_id.as_str().to_owned()),
            sections: vec![InspectSection::Status],
            cursor: None,
            limit: None,
            wait: Some(InspectWaitInput {
                until: Some(InspectWaitUntil::Settled),
                after_generation: None,
                timeout_ms: Some(5),
            }),
        }),
        ..CommandInput::default()
    })
    .expect("an inspect trogonai just built");

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut inspect,
        execute_options(root_id(), "wait-timeout-1", 200),
    ));

    assert!(
        envelope.contains("\"status\":\"wait_timed_out\""),
        "a child that never settles before the deadline answers timed out, carrying the \
             latest authoritative inspection rather than an error: {envelope}"
    );
    assert!(
        envelope.contains("\"error_code\":null"),
        "a timeout is still a reached outcome, not a refusal: {envelope}"
    );
}

#[test]
fn an_inspect_wait_rechecks_attachment_after_every_poll() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);

    // Detaches the child the first time the wait loop sleeps between
    // polls, so the loop's *second* look at attachment, not just its
    // first, is what this test actually exercises. It is wired in from
    // the very first call this runtime makes, not just the wait: the
    // runtime's restart reconciliation and the create/send calls ahead
    // of the wait never sleep when nothing else holds a lock, so the
    // wait loop's own poll is still the first `sleep` this timer ever
    // sees.
    struct DetachDuringWait<'a> {
        inner: &'a dyn Timer,
        sessions: &'a SessionStore,
        host: SessionHost<'a>,
        root_id: SessionId,
        child_id: std::sync::OnceLock<SessionId>,
        detached: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl Timer for DetachDuringWait<'_> {
        async fn sleep(&self, duration: Duration) {
            if !self.detached.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let child_id = self
                    .child_id
                    .get()
                    .expect("the child exists by the time anything waits on it");
                let index =
                    trogonai_harness_subagent::relationship_index::RelationshipIndex::new(self.sessions, &self.root_id);
                let subagent_id = trogonai_harness_types::SubagentId::new(child_id.as_str())
                    .expect("a child id names a subagent too");
                index
                    .remove_child(&subagent_id, &self.host)
                    .await
                    .expect("the index accepts removing the child it just admitted");
            }
            self.inner.sleep(duration).await;
        }
    }

    let detacher = DetachDuringWait {
        inner: harness.timer.as_ref(),
        sessions: &sessions,
        host: harness.host(),
        root_id: root_id(),
        child_id: std::sync::OnceLock::new(),
        detached: std::sync::atomic::AtomicBool::new(false),
    };
    let waiting_host = SessionHost {
        clock: &harness.clock,
        timer: &detacher,
        entropy: &harness.entropy,
        cancel: &harness.cancel,
        tracer: &harness.tracer,
    };
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &waiting_host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("detached-while-waiting".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;
    detacher
        .child_id
        .set(child_id.clone())
        .expect("the detacher's child id is set exactly once, right after create");

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    // Queued through `execute`, same as the timeout test above, so the
    // runtime's one-time reconciliation runs first against an empty
    // queue and this send is not mistaken for stale pre-restart work.
    let mut send = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: "private child context".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");
    let sent = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut send,
        execute_options(root_id(), "send-1", 150),
    ));
    assert!(
        sent.contains("\"ok\":true"),
        "the queued send lands before the wait begins: {sent}"
    );

    let mut inspect = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(child_id.as_str().to_owned()),
            sections: vec![InspectSection::Status],
            cursor: None,
            limit: None,
            wait: Some(InspectWaitInput {
                until: Some(InspectWaitUntil::Settled),
                after_generation: None,
                timeout_ms: Some(500),
            }),
        }),
        ..CommandInput::default()
    })
    .expect("an inspect trogonai just built");

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut inspect,
        execute_options(root_id(), "wait-recheck-1", 200),
    ));

    assert!(
        envelope.contains("\"error_code\":\"child_unavailable\""),
        "a child detached between polls is caught by the next poll's own recheck, not just \
             the check the loop made before it first waited: {envelope}"
    );
    assert!(
        !envelope.contains("private child context"),
        "a caller that lost attachment mid-wait is refused, not handed the child's content: \
             {envelope}"
    );
}

#[test]
fn an_inspect_wait_that_is_already_satisfied_answers_without_polling() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("already-idle".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    // Nothing was ever queued onto this child, so it is idle, and
    // already settled, before the wait is even asked for: the wait
    // subscribes and then reads the manager's own answer, and finds it
    // already satisfies `until`, without ever sleeping on the waiter it
    // just registered.
    let mut inspect = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(child_id.as_str().to_owned()),
            sections: vec![InspectSection::Status],
            cursor: None,
            limit: None,
            wait: Some(InspectWaitInput {
                until: Some(InspectWaitUntil::Settled),
                after_generation: None,
                timeout_ms: Some(60_000),
            }),
        }),
        ..CommandInput::default()
    })
    .expect("an inspect trogonai just built");

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut inspect,
        execute_options(root_id(), "wait-already-settled-1", 200),
    ));

    assert!(
        envelope.contains("\"status\":\"idle\""),
        "a child already settled when the wait is asked for answers with its own settled \
             status, not a timeout, even though a long deadline was given: {envelope}"
    );
    assert!(
        !envelope.contains("wait_timed_out"),
        "a wait satisfied on its first look never reaches the timeout branch at all: \
             {envelope}"
    );
}

#[test]
fn a_model_relationship_attach_with_no_approval_id_registers_one_instead_of_running() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let mut command = Command::Relationship(RelationshipCommand {
        action: RelationshipAction::Attach,
        id: child_id,
        parent_id: None,
    });

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut command,
        execute_options(root_id(), "attach-1", 300),
    ));

    assert!(
        envelope.contains("\"status\":\"awaiting_approval\""),
        "a non-detach relationship with no approval id already in hand registers one \
             rather than running the command: {envelope}"
    );
}

#[test]
fn a_lifecycle_cancel_retires_the_approval_its_child_was_waiting_on() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("scout".to_owned()),
                mode: Some(Mode::Persistent),
                prompt: Some("do the thing".to_owned()),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    // A prompt at create time durably queues the child (`State::Queued`),
    // which is what makes it cancellable: `next_lifecycle_state` refuses
    // `Cancel` from `Idle`.
    block_on(
        runtime.approvals.register_relationship(
            runtime.host.tracer,
            RelationshipRegistration {
                stable_request_id: OperationId::new("attach-request-1").expect("an operation name"),
                child_id: child_id.clone(),
                root_id: root_id(),
                relationship: RelationshipApproval::new(
                    RelationshipAction::Attach,
                    root_id(),
                    OperationId::new("attach-op-1").expect("an operation name"),
                )
                .expect("a change somebody can approve"),
                label: DeliveryContent::new("attach the child").expect("a label that fits"),
                operation_identity_admitted: true,
                timestamp_ms: UnixMillis::new(150),
            },
        ),
    )
    .expect("an approval the record takes");
    assert_eq!(
        runtime.approvals.pending_routes(0, 10).total,
        1,
        "the child has one approval waiting on it before it is cancelled"
    );

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let mut command = Command::Lifecycle(LifecycleCommand {
        action: LifecycleAction::Cancel,
        id: child_id.clone(),
    });

    let envelope = block_on(runtime.execute(
        &mut owner,
        &access,
        &mut command,
        execute_options(root_id(), "cancel-1", 300),
    ));

    assert!(
        envelope.contains("\"ok\":true"),
        "a cancel over a child in a cancellable state finishes the live half through \
             the owner's registry: {envelope}"
    );
    // Proves the call site's guard: `ControlAccess::with_registry`, not
    // `without_registry`. The latter compiles and runs, and would leave
    // this at 1 by silently skipping the approval the cancelled child
    // leaves unanswered.
    assert_eq!(
        runtime.approvals.pending_routes(0, 10).total,
        0,
        "a committed cancellation retires the approval its child was waiting on"
    );
}

#[test]
fn an_admitted_close_joins_and_retires_the_slot_its_child_was_running_on() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));

    let create = CreateCommand::validated(CreateInput {
        name: Some("scout".to_owned()),
        mode: Some(Mode::Persistent),
        prompt: Some("do the thing".to_owned()),
        ..CreateInput::default()
    })
    .expect("a create trogonai just built");

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);

    let created = block_on(runtime.execute_authorized_command(
        &mut owner,
        &access,
        Command::Create(create),
        create_context,
        &defaults(),
    ))
    .expect("a create under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create that lands answers with a receipt")
    };
    let child_id = receipt.target_id;
    assert!(
        owner.find_slot(&child_id).is_some(),
        "a create carrying a prompt wakes the child it just made, leaving a live slot \
             behind for the close below to prove it retired"
    );

    let mut close_context = Context::new(root_id(), UnixMillis::new(200));
    close_context.operation_id = Some(issued_operation_id("close-1", OperationIdentitySource::Model, 1));
    close_context.operation_identity = Some(AdmittedIdentity {
        identity: ReceiptIdentity {
            source: OperationIdentitySource::Model,
            epoch: 1,
        },
        admitted: true,
    });

    let closed = block_on(runtime.execute_authorized_command(
        &mut owner,
        &access,
        Command::Lifecycle(LifecycleCommand {
            action: LifecycleAction::Close,
            id: child_id.clone(),
        }),
        close_context,
        &defaults(),
    ))
    .expect("an admitted close over a child the owner is running");

    assert!(
        matches!(closed, Execution::Receipt(_)),
        "a close the manager commits answers with a receipt"
    );
    // Proves the call site's routing: `Owner::close`, not a bare
    // `Manager::execute`. The latter would still commit the durable close
    // and answer a receipt, but would leave the slot the create above
    // woke running forever, since nothing but `Owner::close`'s own live
    // half - `complete_committed_close`'s shutdown-then-join - ever
    // retires it.
    assert!(
        owner.find_slot(&child_id).is_none(),
        "a committed close joins and retires the slot its child was running on"
    );
}

/// The tools `child_id`'s next turn would be offered, as a fresh capture
/// of its authority reads them.
fn offered_next_turn(
    runtime: &Runtime<'_>,
    child_id: &SessionId,
    registry: &trogonai_harness_tooling::Registry,
) -> Vec<String> {
    let admission = block_on(runtime.capture_admission(&CaptureRequest {
        child_id: child_id.clone(),
        parent_id: root_id(),
        source_id: root_id(),
        configuration: Configuration::new(SubagentName::new("reader").expect("a subagent name")),
        preferences: TurnPreferences {
            model: ModelId::new("session/default").expect("a model name"),
            effort: ReasoningEffort::Auto,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        },
    }))
    .expect("the child's authority resolves");
    offered_names(&admission, registry)
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_read_only_persistent_child_stays_read_only_through_later_messages_and_a_restart() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let registry = shipped_tools_of_every_risk();
    let authority = CapturedHost::over(
        &registry,
        trogonai_harness_permissions::PermissionRuleSet::default(),
        Vec::new(),
    );
    let runtime = Runtime::new(&sessions, &host, root_id(), &authority, &start);
    let mut create_context = Context::new(root_id(), UnixMillis::new(100));
    create_context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(
        runtime.create_child(
            CreateCommand::validated(CreateInput {
                name: Some("reader".to_owned()),
                mode: Some(Mode::Persistent),
                access: Some(trogonai_harness_subagent::ChildAccess::ReadOnly),
                ..CreateInput::default()
            })
            .expect("a create trogonai just built"),
            &mut create_context,
            &defaults(),
        ),
    )
    .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;
    let reads = ["grep_files", "read_file"];
    assert_eq!(offered_next_turn(&runtime, &child_id, &registry), reads);

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);
    let mut send = Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.as_str().to_owned(),
                content: "now change something".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built");
    block_on(runtime.execute_human_command(&mut owner, &access, &mut send, human_command_options("send-1", 200)))
        .expect("a send to a persistent child of the root");
    assert_eq!(
        offered_next_turn(&runtime, &child_id, &registry),
        reads,
        "a later message is still a read-only turn"
    );

    drop(owner);
    drop(runtime);
    let restarted = Runtime::new(&sessions, &host, root_id(), &authority, &start);
    assert_eq!(
        offered_next_turn(&restarted, &child_id, &registry),
        reads,
        "the access is read back from the child's record, not remembered by a process"
    );
}
