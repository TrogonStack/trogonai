#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Exercises managed child sessions and their persisted authority.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionAction;
use trogonai_harness_contracts::permission::{PermissionMode, SessionGrant};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, LeafName, Mode as FileMode, Timer};
use trogonai_harness_permissions::prompt::PromptAnswer;
use trogonai_harness_permissions::root_context::{RootContextError, RootUserContext};
use trogonai_harness_permissions::target::{CallTarget, TargetKind};
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, SUBAGENT_RELATIONSHIP_INDEX_FILE};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted, PreferencesChanged};
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::relationship_index::page_file_name;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_event_log_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::SessionListScope;
use trogonai_harness_session::summary_index::{MigrationCursor, RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT};
use trogonai_harness_session::turn::history_turn_work_id;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_types::config::{ConversationLanguage, EffortName, ReasoningEffort};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::operation::{BoundOperationId, OperationSource};
use trogonai_harness_types::{ModelId, Profile, SessionId, SubagentId, ToolName, UnixMillis, WorkId};
use trogonai_harness_workspace::root::WorkspaceRoot as PermissionWorkspaceRoot;

use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::PersistedApproval;
use trogonai_harness_subagent::authority::{self, HostAuthority, HostAuthorityInput, HostResolveError, HostResolver};
use trogonai_harness_subagent::authority::{
    ResolveError,
    persistence::{AuthorityPersistence, NativeAuthorityPersistence},
};
use trogonai_harness_subagent::command::{
    Command, CommandInput, ConfigureInput, CreateInput, InspectInput, InspectSection, LifecycleInput, MessageSendInput,
    RelationshipAction, RelationshipInput,
};
use trogonai_harness_subagent::communication::{
    ActivityToolName, AdmissionGrants, AppendResult, ApprovalDecision, ApprovalInput, ApprovalKind, ApprovalResponse,
    ApprovalStatus, ApprovalSubject, DeliveryContent, DeliveryInput, DeliveryPayload, Ledger, PreparedFingerprint,
    RegisterApproval, RelationshipApproval, ToolActivity, ToolActivityPhase, ToolAuthorityDecision,
};
use trogonai_harness_subagent::communication::{
    ConsumerId, MAX_ACTIVE_WORK_NOTIFICATIONS, MutationError, PageLimit, ParentAcknowledgement, ParentDeliveryState,
    stable_interval_delivery_id,
};
use trogonai_harness_subagent::communication_manager::{self, BoundaryProjection, DeliveryRoute, PollOutcome};
use trogonai_harness_subagent::communication_store;
use trogonai_harness_subagent::configuration::Configuration;
use trogonai_harness_subagent::control_store;
use trogonai_harness_subagent::create_store::{
    self,
    persistence::{NativeReservationPersistence, ReservationTransaction},
};
use trogonai_harness_subagent::event::EventKind;
use trogonai_harness_subagent::lifecycle::{LifecycleAction, Mode, State};
use trogonai_harness_subagent::limits::{MAX_MESSAGE_BYTES, MAX_ROOT_USER_EVIDENCE_BYTES};
use trogonai_harness_subagent::manager::tree::{
    DepthLimit, MAX_SNAPSHOT_MIGRATION_PAGES, SnapshotCounters, TreeDiagnosticCode, TreeQuery,
};
use trogonai_harness_subagent::manager::{
    AdmittedIdentity, Context, Execution, FailureCode, Manager, Publisher, RelationshipAuthorization,
    TargetAuthorization,
};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::name::SubagentName;
use trogonai_harness_subagent::notification::{NotificationPolicy, NotificationPolicyInput, StopCondition};
use trogonai_harness_subagent::operation::{OperationIdentitySource, OutcomeCode, ReceiptIdentity};
use trogonai_harness_subagent::paging::Cursor;
use trogonai_harness_subagent::queue::QueueStatus;
use trogonai_harness_subagent::relationship_index::{IndexError, MAX_CANDIDATE_READS, RelationshipIndex};
use trogonai_harness_subagent::scheduler_persistence::{ControlRecords, LedgerRecords, NativeSchedulerPersistence};
use trogonai_harness_subagent::text::{CancellationReason, RootUserEvidence};
use trogonai_harness_subagent::tool_host::issue_locked_manager_operation_identity;
use trogonai_harness_subagent::work_events::{ApprovalTransition, TransitionInput, append_revision, await_approval};

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";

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

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SameEntropy,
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
            entropy: SameEntropy,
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

/// What a file that is not the one the runtime wrote looks like.
const MALFORMED: &[u8] = b"malformed";

/// What the snapshot of who might still need migrating is filed under.
const MIGRATION_SNAPSHOT_FILE: &str = "relationship-migration-index.json";

/// What a control record that stopped halfway through being written looks like.
const HALF_A_RECORD: &[u8] = br#"{"schema_version":1"#;

/// What a child's control record is filed under.
const CONTROL_RECORD_FILE: &str = "control.json";

/// Which directory sync of a create is the control record's own.
///
/// Faults here belong to the host, so the call is named by its place in the sequence a create
/// actually makes, counted from one. This is the sync of the rename that puts the control
/// record under its name, which is the moment a commit cannot be told apart from a crash.
const CONTROL_RECORD_SYNC: u32 = 9;

/// Which directory sync of an attach is the relationship projection's own.
///
/// Counted the same way as [`CONTROL_RECORD_SYNC`], and for the same reason.
/// This one is a write to the parent's index, which runs before the control
/// record that would make the edge real.
const RELATIONSHIP_PREPUBLISH_SYNC: u32 = 7;

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new(PROJECT).expect("an absolute root")
}

/// A fresh home with one session directory per name, and an index listing them.
struct Env {
    home: Arc<MemoryPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
    store: SessionStore,
}

impl Env {
    fn holding_with(harness: &Harness, names: &[&str]) -> Self {
        let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
        let store = Self::store_over(&home);
        for name in names {
            let started = block_on(start_event_log_session(
                &store,
                DurableSessionState::new(session(name), workspace(), UnixMillis::new(1), preferences()),
                &Options::default(),
                HeldCommitWait {
                    within: Duration::from_millis(2000),
                    clock: Arc::clone(&harness.clock),
                    timer: Arc::clone(&harness.timer),
                    cancel: harness.cancel.clone(),
                },
                &harness.host(),
            ))
            .expect("a fresh session");
            drop(started);
        }
        Self { home, sessions, store }
    }

    fn store_over(home: &Arc<MemoryPrivateDir>) -> SessionStore {
        let root = block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable))
            .expect("a root under a fresh home");
        SessionStore::new(root, workspace(), Arc::new(Settings))
    }

    /// A store over the same home that may not write.
    fn read_only(&self) -> SessionStore {
        let root = block_on(SessionsRoot::from_home(self.home.as_ref(), HOME, OpenMode::ReadOnly))
            .expect("a read-only root over the same home");
        SessionStore::new(root, workspace(), Arc::new(Settings))
    }

    /// A second store over the same home, which is what a restart looks like.
    fn reopened(&self) -> SessionStore {
        Self::store_over(&self.home)
    }

    /// Commits those turns to one session, the way a run of it would have.
    ///
    /// Here the transcript is the event log, so the turns are appended as the frames a finished
    /// turn leaves behind and the session is let go of again.
    fn write_history(&self, harness: &Harness, id: &str, at: i64, history: Vec<HistoryTurn>) {
        let mut writable = block_on(self.store.root().resume_for_write(
            &session(id),
            &Options::default(),
            &harness.host(),
        ))
        .expect("a session taken up for writing");
        for turn in history {
            let work_id = history_turn_work_id(&turn).cloned();
            block_on(writable.append_event(
                Event::HistoryTurnCommitted(HistoryTurnCommitted {
                    conversation_language:
                        ConversationLanguage::new(ConversationLanguage::UNDETERMINED).expect("a language tag"),
                    total_input_tokens: 2,
                    total_output_tokens: 3,
                    work_id,
                    turn,
                }),
                UnixMillis::new(at),
                FailedTailDisposition::RetryExpectedTail,
                &Options::default(),
                &harness.host(),
            ))
            .expect("a turn that landed");
        }
    }

    /// Puts what is stored into the index a migration walks.
    ///
    /// Here the listing is built by whoever needs it, so this is the listing that needs it.
    fn index_sessions(&self, harness: &Harness) {
        block_on(trogonai_harness_session::listing::invalidate_index(
            &self.store,
            &harness.host(),
        ))
        .expect("an index set aside");
        block_on(trogonai_harness_session::listing::list_resumable_page(
            &self.store,
            SessionListScope::CurrentWorkspace,
            None,
            None,
            &harness.host(),
        ))
        .expect("a page of what could be resumed");
    }

    /// Puts a directory where the resume index's marker file goes.
    fn block_index_marker(&self) {
        self.sessions.put_dir(
            trogonai_harness_session::summary_index::MARKER_FILE,
            FileMode::PRIVATE_DIR,
        );
    }

    fn unblock_index_marker(&self) {
        block_on(self.sessions.remove_child(
            &LeafName::new(trogonai_harness_session::summary_index::MARKER_FILE).expect("a name trogonai chose itself"),
        ))
        .expect("a blocker that went away");
    }

    /// Which sessions the resume projection lists right now.
    fn resumable(&self, harness: &Harness) -> Vec<SessionId> {
        block_on(trogonai_harness_session::listing::list_resumable_page(
            &self.store,
            SessionListScope::CurrentWorkspace,
            None,
            None,
            &harness.host(),
        ))
        .expect("a page of what could be resumed")
        .summaries
        .into_iter()
        .map(|summary| summary.id)
        .collect()
    }

    fn control(&self, child_id: &str) -> control_store::Record {
        let mut capability = block_on(self.store.open_subagent_control_read_only(&session(child_id)))
            .expect("a hold on the subagent branch");
        block_on(control_store::Store::new(&mut capability, session(child_id)).load()).expect("a filed control record")
    }

    fn write_managed(&self, child_id: &str, name: &str, bytes: &[u8]) {
        let mut capability = block_on(self.store.open_subagent_control_writable(&session(child_id)))
            .expect("a writable hold on the subagent branch");
        block_on(capability.atomic_replace(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(name).expect("a managed file name"),
            bytes,
        ))
        .expect("the bytes to land");
    }

    fn read_managed(&self, child_id: &str, name: &str) -> Vec<u8> {
        let mut capability = block_on(self.store.open_subagent_control_writable(&session(child_id)))
            .expect("a writable hold on the subagent branch");
        let file = block_on(capability.open_file_read_only(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(name).expect("a managed file name"),
        ))
        .expect("a file that is there");
        block_on(file.read_to_end(16)).expect("bytes that read back")
    }

    fn read_managed_up_to(&self, child_id: &str, name: &str, max_bytes: usize) -> Vec<u8> {
        let mut capability = block_on(self.store.open_subagent_control_writable(&session(child_id)))
            .expect("a writable hold on the subagent branch");
        let file = block_on(capability.open_file_read_only(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(name).expect("a managed file name"),
        ))
        .expect("a file that is there");
        block_on(file.read_to_end(max_bytes)).expect("bytes that read back")
    }

    fn delete_managed(&self, child_id: &str, name: &str) {
        let mut capability = block_on(self.store.open_subagent_control_writable(&session(child_id)))
            .expect("a writable hold on the subagent branch");
        block_on(capability.delete(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(name).expect("a managed file name"),
        ))
        .expect("a file that went away");
    }

    /// Edits the child's control record, filing whatever the caller made of it.
    fn write_control(&self, child_id: &str, edit: impl FnOnce(&mut control_store::Record)) {
        let mut capability = block_on(self.store.open_subagent_control_writable(&session(child_id)))
            .expect("a writable hold on the subagent branch");
        let mut store = control_store::Store::new(&mut capability, session(child_id));
        let mut record = block_on(store.load()).expect("a filed control record");
        edit(&mut record);
        block_on(store.save(&record)).expect("a filed control record");
    }

    /// The child's outbox, as it stands.
    fn ledger(&self, child_id: &str) -> Ledger {
        let mut capability = block_on(self.store.open_subagent_control_read_only(&session(child_id)))
            .expect("a hold on the subagent branch");
        block_on(communication_store::Store::new(&mut capability, session(child_id)).load()).expect("a filed outbox")
    }

    /// Edits the child's outbox, filing whatever the caller made of it.
    fn write_ledger(&self, child_id: &str, edit: impl FnOnce(&mut Ledger)) {
        let mut capability = block_on(self.store.open_subagent_control_writable(&session(child_id)))
            .expect("a writable hold on the subagent branch");
        let mut store = communication_store::Store::new(&mut capability, session(child_id));
        let mut ledger = block_on(store.load_optional())
            .expect("an outbox that reads")
            .unwrap_or_else(|| Ledger::new(session(child_id)));
        edit(&mut ledger);
        block_on(store.save(&ledger)).expect("a filed outbox");
    }
}

fn create(name: &str, prompt: Option<&str>) -> Command {
    create_as(name, Mode::Persistent, prompt)
}

fn create_as(name: &str, mode: Mode, prompt: Option<&str>) -> Command {
    Command::validated(CommandInput {
        create: Some(CreateInput {
            name: Some(name.to_owned()),
            mode: Some(mode),
            prompt: prompt.map(str::to_owned),
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
    .expect("a create command")
}

fn send(id: &str, content: &str) -> Command {
    Command::validated(CommandInput {
        message: Some(trogonai_harness_subagent::command::MessageInput {
            send: Some(MessageSendInput {
                id: id.to_owned(),
                content: content.to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send command")
}

fn configure(id: &str) -> Command {
    Command::validated(CommandInput {
        configure: Some(ConfigureInput {
            id: id.to_owned(),
            name: Some("renamed".to_owned()),
            model: Some("test/other-model".to_owned()),
            effort: Some(ReasoningEffort::Named(
                EffortName::new("low").expect("an effort a provider named"),
            )),
            permission_mode: Some(PermissionMode::Ask),
            notifications: None,
        }),
        ..CommandInput::default()
    })
    .expect("a configure command")
}

fn bound(invocation: &str, epoch: u64) -> OperationId {
    OperationId::new(BoundOperationId::issued(invocation, OperationSource::Model, epoch).to_string())
        .expect("an operation id")
}

/// A call whose name the manager issued and whose issuer still admits it.
fn admitted_context(
    actor: &str,
    operation_id: &OperationId,
    epoch: u64,
    at: i64,
    created_child_id: Option<&str>,
) -> Context {
    let mut context = Context::new(session(actor), UnixMillis::new(at));
    context.operation_id = Some(operation_id.clone());
    context.operation_identity = Some(AdmittedIdentity {
        identity: ReceiptIdentity {
            source: OperationIdentitySource::Model,
            epoch,
        },
        admitted: true,
    });
    context.created_child_id = created_child_id.map(session);
    context
}

fn configure_named(id: &str, name: &str) -> Command {
    Command::validated(CommandInput {
        configure: Some(ConfigureInput {
            id: id.to_owned(),
            name: Some(name.to_owned()),
            model: None,
            effort: None,
            permission_mode: None,
            notifications: None,
        }),
        ..CommandInput::default()
    })
    .expect("a configure command")
}

fn lifecycle(id: &str, action: LifecycleAction) -> Command {
    Command::validated(CommandInput {
        lifecycle: Some(LifecycleInput {
            id: id.to_owned(),
            action,
        }),
        ..CommandInput::default()
    })
    .expect("a lifecycle command")
}

fn inspect(id: &str, limit: usize) -> Command {
    inspect_sections(id, limit, &InspectSection::ALL)
}

fn inspect_sections(id: &str, limit: usize, sections: &[InspectSection]) -> Command {
    Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(id.to_owned()),
            sections: sections.to_vec(),
            limit: Some(limit),
            ..InspectInput::default()
        }),
        ..CommandInput::default()
    })
    .expect("an inspect command")
}

fn receipt(execution: Execution) -> trogonai_harness_subagent::operation::OperationReceipt {
    match execution {
        Execution::Receipt(receipt) => receipt,
        Execution::Inspection(_) => panic!("a change was asked for, not a reading"),
    }
}

fn inspection(execution: Execution) -> trogonai_harness_subagent::manager::Inspection {
    match execution {
        Execution::Inspection(inspection) => *inspection,
        Execution::Receipt(_) => panic!("a reading was asked for, not a change"),
    }
}

fn turn(user: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
}

fn work_turn(user: &str, assistant: &str, work_id: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new(user).for_work(WorkId::new(work_id).expect("a work id")),
        assistant,
    )))
}

/// Moves a child, the way its parent would, and expects the move to land.
fn relationship(
    harness: &Harness,
    manager: &Manager<'_>,
    actor: &str,
    operation: &str,
    action: RelationshipAction,
    child_id: &str,
    parent_id: Option<&str>,
) {
    let command = Command::validated(CommandInput {
        relationship: Some(RelationshipInput {
            action,
            id: child_id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
        }),
        ..CommandInput::default()
    })
    .expect("a relationship command");
    let mut moving = context(actor, operation, 1);
    moving.relationship_authorization = if action == RelationshipAction::Detach {
        RelationshipAuthorization::None
    } else {
        RelationshipAuthorization::Direct
    };
    let moved = receipt(block_on(manager.execute(&harness.host(), &command, &moving)).expect("a move that lands"));
    assert_eq!(moved.code, OutcomeCode::RelationshipChanged);
}

/// What the parent would take in next, and what acknowledging it says.
fn boundary(
    harness: &Harness,
    deliveries: &communication_manager::Manager<'_>,
    route: DeliveryRoute<'_>,
) -> ParentAcknowledgement {
    let projection =
        block_on(deliveries.prepare_parent_boundary(&harness.host(), route, ParentDeliveryState::TurnBoundary, None))
            .expect("a decision about a parent between turns");
    match projection {
        BoundaryProjection::Inject { acknowledgement, .. } => acknowledgement,
        BoundaryProjection::Wait => panic!("a parent between turns takes the delivery in"),
    }
}

fn milestone(name: &str) -> Command {
    Command::validated(CommandInput {
        message: Some(trogonai_harness_subagent::command::MessageInput {
            send: None,
            milestone: Some(trogonai_harness_subagent::command::MessageMilestoneInput { name: name.to_owned() }),
        }),
        ..CommandInput::default()
    })
    .expect("a milestone command")
}

/// The context a person's request would have been written down as.
fn root_context(request: &str) -> RootUserContext {
    RootUserContext::from_history(request, &[]).expect("a canonical root context")
}

/// What the person at the top of the tree said, when it is admissible.
fn evidence(messages: &[&str]) -> Option<RootUserEvidence> {
    RootUserEvidence::new(messages.iter().map(|said| (*said).to_owned()).collect())
}

/// Says the child hangs off that parent, in the child's own record and the index.
fn write_canonical_parent(harness: &Harness, env: &Env, child_id: &str, parent_id: &str) {
    let mut capability = block_on(env.store.open_subagent_control_writable(&session(child_id)))
        .expect("a writable hold on the subagent branch");
    let mut control = control_store::Store::new(&mut capability, session(child_id));
    block_on(control.save(&detached_record(child_id, parent_id))).expect("a filed control record");
    drop(capability);
    block_on(
        RelationshipIndex::new(&env.store, &session(parent_id))
            .ensure_child(&SubagentId::new(child_id).expect("a child id"), &harness.host()),
    )
    .expect("a child the index knows about");
}

/// The record a child written by hand starts from.
fn detached_record(child_id: &str, parent_id: &str) -> control_store::Record {
    control_store::Record {
        child_id: session(child_id),
        generation: 0,
        parent_id: Some(session(parent_id)),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("fixture").expect("a subagent name"),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Auto,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: trogonai_harness_subagent::ChildAccess::Full,
            isolation: trogonai_harness_subagent::ChildIsolation::Shared,
        },
        state: State::Idle,
        archived_from: None,
        queue: Vec::new(),
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        worktree: None,
    }
}

/// Every count of one snapshot stayed inside what one page may read.
fn assert_bounded(counted: SnapshotCounters) {
    assert!(counted.discovery_session_ids <= MAX_CANDIDATE_READS);
    assert!(counted.relationship_reads <= MAX_CANDIDATE_READS);
    assert!(counted.control_reads <= MAX_CANDIDATE_READS);
    assert!(counted.candidates_owned <= MAX_CANDIDATE_READS);
}

/// A query for one page of the tree under `root`.
fn paging(root: &str, limit: usize) -> TreeQuery {
    TreeQuery {
        limit: trogonai_harness_subagent::PageLimit::new(limit).expect("a page size"),
        ..TreeQuery::new(session(root))
    }
}

/// Moves one child, and expects the move to have happened.
fn execute_relationship(
    harness: &Harness,
    manager: &Manager<'_>,
    actor: &str,
    operation: &str,
    action: RelationshipAction,
    child_id: &str,
    parent_id: Option<&str>,
) {
    let mut moving = context(actor, operation, 1);
    if action != RelationshipAction::Detach {
        moving.relationship_authorization = RelationshipAuthorization::Direct;
    }
    let done = block_on(manager.execute(
        &harness.host(),
        &relationship_command(action, child_id, parent_id),
        &moving,
    ))
    .expect("a child that moved");
    assert_eq!(receipt(done).code, OutcomeCode::RelationshipChanged);
}

/// One tool, by name.
/// Where `child_id` sits in `parent_id`'s index, when it sits anywhere.
fn slot(
    env: &Env,
    parent_id: &str,
    child_id: &str,
) -> Option<trogonai_harness_subagent::relationship_index::LookupResult> {
    block_on(
        RelationshipIndex::new(&env.store, &session(parent_id))
            .lookup_slot(&SubagentId::new(child_id).expect("a child id")),
    )
    .expect("an index that reads")
}

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a tool name")
}

/// A create command asking for one permission mode.
fn create_asking(name: &str, mode: PermissionMode) -> Command {
    Command::validated(CommandInput {
        create: Some(CreateInput {
            name: Some(name.to_owned()),
            mode: Some(Mode::Persistent),
            permission_mode: Some(mode),
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
    .expect("a create command")
}

/// What a relationship approval is asked for.
struct RelationshipApprovalRequest<'call> {
    id: &'call str,
    action: RelationshipAction,
    child_id: &'call str,
    prospective_parent_id: &'call str,
    operation_id: &'call str,
    label: &'call str,
    created_at: i64,
}

/// One approval of a change to who a child's parent is.
fn relationship_approval_input(request: RelationshipApprovalRequest<'_>) -> ApprovalInput {
    ApprovalInput {
        id: OperationId::new(request.id).expect("an operation id"),
        child_id: session(request.child_id),
        root_id: session(request.prospective_parent_id),
        subject: ApprovalSubject::Relationship(
            RelationshipApproval::new(
                request.action,
                session(request.prospective_parent_id),
                OperationId::new(request.operation_id).expect("an operation id"),
            )
            .expect("a change somebody can approve"),
        ),
        prepared_fingerprint: PreparedFingerprint::of_relationship(
            request.action,
            request.child_id,
            request.prospective_parent_id,
            request.operation_id,
        ),
        label: DeliveryContent::new(request.label).expect("a label that fits"),
        explanation: None,
        created_at_ms: UnixMillis::new(request.created_at),
    }
}

/// Writes one approval down and then the answer allowing it this once.
fn approve_once(persistence: &DurableRegistry<'_>, approval: &ApprovalInput, answered_at: i64) {
    block_on(persistence.register(PersistedApproval {
        input: approval,
        operation_identity_admitted: false,
    }))
    .expect("an approval that was written down");
    block_on(persistence.commit_response(
        &ApprovalResponse {
            request_id: approval.id.clone(),
            child_id: approval.child_id.clone(),
            decision: PromptAnswer::Once,
            timestamp_ms: UnixMillis::new(answered_at),
        },
        approval.identity_fingerprint(),
    ))
    .expect("an answer that was written down");
}

/// One command asking for a change to who a child's parent is.
fn relationship_command(action: RelationshipAction, child_id: &str, parent_id: Option<&str>) -> Command {
    Command::validated(CommandInput {
        relationship: Some(RelationshipInput {
            action,
            id: child_id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
        }),
        ..CommandInput::default()
    })
    .expect("a relationship command")
}

/// Brings the outbox's lock file into being, before any fault is armed.
///
/// A fault here stays until it is lifted, so whatever the commit path would have created on its
/// way has to exist first for the fault to mean the same thing.
fn materialize_outbox_lock(harness: &Harness, store: &SessionStore, child_id: &str) {
    let mut capability = block_on(store.open_subagent_control_writable(&session(child_id)))
        .expect("a writable hold on the subagent branch");
    let mut outbox = communication_store::Store::new(&mut capability, session(child_id));
    drop(
        block_on(outbox.acquire_lock(harness.clock.as_ref(), harness.timer.as_ref(), &harness.cancel))
            .expect("the writer's lock"),
    );
}

/// A policy that reports as often as one can be asked to.
fn reporting_every_millisecond() -> NotificationPolicy {
    NotificationPolicy::validated(NotificationPolicyInput {
        report_interval_ms: Some(1),
        ..NotificationPolicyInput::default()
    })
    .expect("a notification policy")
}

/// Takes one work policy through the whole admission a writer performs.
///
/// The lock, the read, the change and the write, in that order, so that a
/// second caller reads what the first one filed rather than what it started
/// from.
fn admit_capacity_policy(
    harness: &Harness,
    store: &SessionStore,
    child_id: &str,
    work_id: &str,
) -> Result<(), MutationError> {
    let mut capability = block_on(store.open_subagent_control_writable(&session(child_id)))
        .expect("a writable hold on the subagent branch");
    let mut outbox = communication_store::Store::new(&mut capability, session(child_id));
    let lock = block_on(outbox.acquire_lock(harness.clock.as_ref(), harness.timer.as_ref(), &harness.cancel))
        .expect("the writer's lock");
    let mut ledger = block_on(outbox.load()).expect("a filed outbox");
    let admitted = ledger.upsert_work_notification(
        OperationId::new(work_id).expect("an operation id"),
        reporting_every_millisecond(),
        UnixMillis::new(10),
    );
    if admitted.is_ok() {
        block_on(outbox.save(&ledger)).expect("a filed outbox");
    }
    drop(lock);
    admitted
}

/// A parent, a child of it running its first turn, and a policy reporting on it.
fn setup_running_interval_work(harness: &Harness, child_id: &str, work_id: &str) -> Env {
    let env = Env::holding_with(harness, &["interval-parent", child_id]);
    let manager = Manager::new(&env.store);
    let announcing = Command::validated(CommandInput {
        create: Some(CreateInput {
            name: Some("interval-worker".to_owned()),
            mode: Some(Mode::Persistent),
            prompt: Some("work".to_owned()),
            notifications: Some(NotificationPolicyInput {
                report_interval_ms: Some(100),
                ..NotificationPolicyInput::default()
            }),
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
    .expect("a create command");
    let mut creating = context("interval-parent", work_id, 0);
    creating.created_child_id = Some(session(child_id));
    block_on(manager.execute(&harness.host(), &announcing, &creating)).expect("a child that was started");

    let deliveries = communication_manager::Manager::new(&env.store);
    assert_eq!(
        block_on(deliveries.capture_work_policy(
            &harness.host(),
            &session(child_id),
            &OperationId::new(work_id).expect("an operation id"),
            env.control(child_id).configuration.notifications.clone(),
            UnixMillis::new(0),
        ))
        .expect("a policy the outbox accepts"),
        Some(UnixMillis::new(100))
    );
    env.write_control(child_id, |record| {
        start_first_work(record, UnixMillis::new(1));
    });
    env
}

/// Settles a child's first queued turn, the way finishing it would.
fn finish_first_work(record: &mut control_store::Record, status: QueueStatus, state: State, at: UnixMillis) {
    let work_id = record.queue[0].id.clone();
    record.queue[0].status = status;
    record.state = state;
    append_revision(
        record,
        &[TransitionInput {
            work_item_id: work_id,
            previous: Some(QueueStatus::Running),
            current: status,
            reason: None,
        }],
        at,
    )
    .expect("a revision that fits");
}

/// Puts a child's first queued turn into running, as a run of it would.
fn start_first_work(record: &mut control_store::Record, at: UnixMillis) {
    let work_id = record.queue[0].id.clone();
    record.queue[0].status = QueueStatus::Running;
    record.state = State::Running;
    append_revision(
        record,
        &[TransitionInput {
            work_item_id: work_id,
            previous: Some(QueueStatus::Pending),
            current: QueueStatus::Running,
            reason: None,
        }],
        at,
    )
    .expect("a revision that fits");
}

/// Walks a child's first queued turn through running and then into failure.
fn mark_failed(record: &mut control_store::Record, reason: &str) {
    let work_id = record.queue[0].id.clone();
    record.queue[0].status = QueueStatus::Running;
    record.state = State::Running;
    append_revision(
        record,
        &[TransitionInput {
            work_item_id: work_id.clone(),
            previous: Some(QueueStatus::Pending),
            current: QueueStatus::Running,
            reason: None,
        }],
        UnixMillis::new(2),
    )
    .expect("a revision that fits");
    record.queue[0].status = QueueStatus::Failed;
    record.state = State::Failed;
    append_revision(
        record,
        &[TransitionInput {
            work_item_id: work_id,
            previous: Some(QueueStatus::Running),
            current: QueueStatus::Failed,
            reason: CancellationReason::new(reason),
        }],
        UnixMillis::new(3),
    )
    .expect("a revision that fits");
}

/// A context for one call, carrying only what that call was given.
fn context(actor: &str, operation: &str, at: i64) -> Context {
    let mut context = Context::new(session(actor), UnixMillis::new(at));
    context.operation_id = Some(OperationId::new(operation).expect("an operation id"));
    context
}

#[test]
fn manager_create_reload_send_and_inspect_are_durable() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let injected = CountingRelationships {
        sessions: &env.store,
        calls: calls.clone(),
    };
    let manager = Manager::with_backend(&injected, Default::default());

    let projector =
        trogonai_harness_subagent::parent_delivery_projector::Projector::with_persistence(&injected, &env.store);
    assert!(block_on(projector.prepare(&harness.host(), &session("parent-id"))).is_none());
    assert!(calls.get() > 0);
    let before_create = calls.get();
    let mut creating = context("parent-id", "op-create", 10);
    creating.created_child_id = Some(session("child-id"));
    let created = receipt(
        block_on(manager.execute(&harness.host(), &create("research", Some("inspect storage")), &creating))
            .expect("a child that was started"),
    );
    assert_eq!(created.code, OutcomeCode::Created);
    assert!(calls.get() > before_create);

    let queued = receipt(
        block_on(manager.execute(
            &harness.host(),
            &send("child-id", "continue"),
            &context("parent-id", "op-send", 11),
        ))
        .expect("a turn that was queued"),
    );
    assert_eq!(queued.code, OutcomeCode::MessageQueued);

    env.write_history(
        &harness,
        "child-id",
        12,
        vec![work_turn("inspect storage", "The durable child response.", "op-create")],
    );
    env.write_ledger("child-id", |ledger| {
        ledger
            .append_delivery(DeliveryInput {
                id: OperationId::new("tool-started").expect("an operation id"),
                source_id: session("child-id"),
                target_id: session("parent-id"),
                work_id: Some(OperationId::new("op-create").expect("an operation id")),
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms: UnixMillis::new(12),
                payload: DeliveryPayload::ToolActivity(ToolActivity {
                    tool_name: ActivityToolName::new("read_file").expect("a tool name"),
                    phase: ToolActivityPhase::Started,
                }),
            })
            .expect("a delivery the ledger accepts");
    });

    let inspected = inspection(
        block_on(manager.execute(
            &harness.host(),
            &inspect("child-id", 20),
            &Context::new(session("parent-id"), UnixMillis::new(12)),
        ))
        .expect("a reading of the child"),
    );

    assert_eq!(inspected.status, Some(State::Queued));
    assert_eq!(inspected.messages.len(), 2);
    assert_eq!(inspected.events.len(), 4);
    assert!(matches!(inspected.events[0].kind, EventKind::Created));
    assert!(matches!(inspected.events[1].kind, EventKind::WorkTransition { .. }));
    assert!(matches!(inspected.events[2].kind, EventKind::MessageQueued { .. }));
    assert!(matches!(inspected.events[3].kind, EventKind::WorkTransition { .. }));
    assert_eq!(inspected.parent_id, Some(session("parent-id")));
    assert_eq!(inspected.history_len, Some(1));
    assert_eq!(inspected.history.len(), 1);
    assert_eq!(
        inspected.history[0].assistant.as_ref().map(|taken| taken.text.as_str()),
        Some("The durable child response.")
    );
    assert_eq!(
        inspected.history[0].work_id.as_ref().map(WorkId::as_str),
        Some("op-create")
    );
    assert_eq!(inspected.tool_activity.len(), 1);
    assert_eq!(inspected.tool_activity[0].tool_name.as_str(), "read_file");
    assert_eq!(inspected.tool_activity[0].phase, ToolActivityPhase::Started);

    let native = Manager::new(&env.store);
    let query = TreeQuery::new(session("parent-id"));
    assert_eq!(
        block_on(manager.snapshot(&harness.host(), &query)).unwrap(),
        block_on(native.snapshot(&harness.host(), &query)).unwrap()
    );
    let missing = inspect("absent", 20);
    let ctx = Context::new(session("parent-id"), UnixMillis::new(13));
    assert_eq!(
        block_on(manager.execute(&harness.host(), &missing, &ctx)),
        block_on(native.execute(&harness.host(), &missing, &ctx))
    );
    let reopened = env.reopened();
    let restarted = Manager::new(&reopened);
    let reloaded = inspection(
        block_on(restarted.execute(
            &harness.host(),
            &inspect("child-id", 20),
            &Context::new(session("parent-id"), UnixMillis::new(13)),
        ))
        .expect("a reading after a restart"),
    );
    assert_eq!(reloaded.messages.len(), 2);
    assert_eq!(
        reloaded.history[0].assistant.as_ref().map(|taken| taken.text.as_str()),
        Some("The durable child response.")
    );
    assert_eq!(reloaded.tool_activity[0].tool_name.as_str(), "read_file");
}

#[test]
fn native_manager_create_reload_send_and_inspect_are_durable() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let injected = CountingRelationships {
        sessions: &env.store,
        calls: calls.clone(),
    };
    let manager = Manager::new(&env.store);

    let projector =
        trogonai_harness_subagent::parent_delivery_projector::Projector::with_persistence(&injected, &env.store);
    assert!(block_on(projector.prepare(&harness.host(), &session("parent-id"))).is_none());
    assert!(calls.get() > 0);

    let mut creating = context("parent-id", "op-create", 10);
    creating.created_child_id = Some(session("child-id"));
    let created = receipt(
        block_on(manager.execute(&harness.host(), &create("research", Some("inspect storage")), &creating))
            .expect("a child that was started"),
    );
    assert_eq!(created.code, OutcomeCode::Created);

    let queued = receipt(
        block_on(manager.execute(
            &harness.host(),
            &send("child-id", "continue"),
            &context("parent-id", "op-send", 11),
        ))
        .expect("a turn that was queued"),
    );
    assert_eq!(queued.code, OutcomeCode::MessageQueued);

    env.write_history(
        &harness,
        "child-id",
        12,
        vec![work_turn("inspect storage", "The durable child response.", "op-create")],
    );
    env.write_ledger("child-id", |ledger| {
        ledger
            .append_delivery(DeliveryInput {
                id: OperationId::new("tool-started").expect("an operation id"),
                source_id: session("child-id"),
                target_id: session("parent-id"),
                work_id: Some(OperationId::new("op-create").expect("an operation id")),
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms: UnixMillis::new(12),
                payload: DeliveryPayload::ToolActivity(ToolActivity {
                    tool_name: ActivityToolName::new("read_file").expect("a tool name"),
                    phase: ToolActivityPhase::Started,
                }),
            })
            .expect("a delivery the ledger accepts");
    });

    let inspected = inspection(
        block_on(manager.execute(
            &harness.host(),
            &inspect("child-id", 20),
            &Context::new(session("parent-id"), UnixMillis::new(12)),
        ))
        .expect("a reading of the child"),
    );

    assert_eq!(inspected.status, Some(State::Queued));
    assert_eq!(inspected.messages.len(), 2);
    assert_eq!(inspected.events.len(), 4);
    assert!(matches!(inspected.events[0].kind, EventKind::Created));
    assert!(matches!(inspected.events[1].kind, EventKind::WorkTransition { .. }));
    assert!(matches!(inspected.events[2].kind, EventKind::MessageQueued { .. }));
    assert!(matches!(inspected.events[3].kind, EventKind::WorkTransition { .. }));
    assert_eq!(inspected.parent_id, Some(session("parent-id")));
    assert_eq!(inspected.history_len, Some(1));
    assert_eq!(inspected.history.len(), 1);
    assert_eq!(
        inspected.history[0].assistant.as_ref().map(|taken| taken.text.as_str()),
        Some("The durable child response.")
    );
    assert_eq!(
        inspected.history[0].work_id.as_ref().map(WorkId::as_str),
        Some("op-create")
    );
    assert_eq!(inspected.tool_activity.len(), 1);
    assert_eq!(inspected.tool_activity[0].tool_name.as_str(), "read_file");
    assert_eq!(inspected.tool_activity[0].phase, ToolActivityPhase::Started);

    let reopened = env.reopened();
    let restarted = Manager::new(&reopened);
    let reloaded = inspection(
        block_on(restarted.execute(
            &harness.host(),
            &inspect("child-id", 20),
            &Context::new(session("parent-id"), UnixMillis::new(13)),
        ))
        .expect("a reading after a restart"),
    );
    assert_eq!(reloaded.messages.len(), 2);
    assert_eq!(
        reloaded.history[0].assistant.as_ref().map(|taken| taken.text.as_str()),
        Some("The durable child response.")
    );
    assert_eq!(reloaded.tool_activity[0].tool_name.as_str(), "read_file");
}

#[test]
fn manager_persists_inherited_root_context_and_replay_keeps_first_admission() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let create = create("research", Some("inspect storage"));

    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    creating.root_user_intent_context = Some(root_context("inspect storage"));
    creating.root_user_evidence = evidence(&["Do not modify files.", "Inspect storage."]);
    let created =
        receipt(block_on(manager.execute(&harness.host(), &create, &creating)).expect("a child that was started"));

    let mut replaying = context("parent-id", "op-create", 2);
    replaying.created_child_id = Some(session("child-id"));
    replaying.root_user_intent_context = Some(root_context("replacement context"));
    replaying.root_user_evidence = evidence(&["Replacement must not win."]);
    let replayed = receipt(
        block_on(manager.execute(&harness.host(), &create, &replaying)).expect("the answer the first call already got"),
    );
    assert_eq!(created.generation, replayed.generation);

    let mut sending = context("parent-id", "op-send", 3);
    sending.root_user_intent_context = Some(root_context("continue"));
    sending.root_user_evidence = evidence(&["Do not modify files.", "Continue inspection."]);
    block_on(manager.execute(&harness.host(), &send("child-id", "continue"), &sending))
        .expect("a turn that was queued");

    let record = env.control("child-id");
    assert_eq!(record.queue.len(), 2);
    assert_eq!(
        record.queue[0]
            .root_user_intent_context
            .as_ref()
            .map(RootUserContext::current_request),
        Some("inspect storage")
    );
    assert_eq!(
        record.queue[1]
            .root_user_intent_context
            .as_ref()
            .map(RootUserContext::current_request),
        Some("continue")
    );
    assert_eq!(
        record.queue[0]
            .root_user_evidence
            .as_ref()
            .map(RootUserEvidence::messages),
        Some(["Do not modify files.".to_owned(), "Inspect storage.".to_owned()].as_slice())
    );
    assert_eq!(
        record.queue[1]
            .root_user_evidence
            .as_ref()
            .map(|taken| taken.messages()[1].as_str()),
        Some("Continue inspection.")
    );

    assert_eq!(
        RootUserContext::parse("assistant_task: continue\n"),
        Err(RootContextError::NotCanonical)
    );
}

#[test]
fn manager_preserves_one_off_authority_and_fails_oversized_child_evidence_closed() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "one-off-child", "oversized-child"]);
    let manager = Manager::new(&env.store);

    let mut one_off = context("parent-id", "op-one-off-authority", 1);
    one_off.created_child_id = Some(session("one-off-child"));
    one_off.root_user_evidence = evidence(&["Do not modify files.", "Inspect README only."]);
    block_on(manager.execute(
        &harness.host(),
        &create_as("one off inspection", Mode::OneOff, Some("inspect README")),
        &one_off,
    ))
    .expect("a child that was started");
    let one_off_record = env.control("one-off-child");
    assert_eq!(
        one_off_record.queue[0]
            .root_user_evidence
            .as_ref()
            .map(|taken| taken.messages()[0].as_str()),
        Some("Do not modify files.")
    );

    let too_long = "x".repeat(MAX_ROOT_USER_EVIDENCE_BYTES + 1);
    assert_eq!(RootUserEvidence::new(vec![too_long]), None);

    let mut oversized = context("parent-id", "op-oversized-authority", 2);
    oversized.created_child_id = Some(session("oversized-child"));
    block_on(manager.execute(
        &harness.host(),
        &create_as("oversized authority", Mode::Persistent, Some("continue safely")),
        &oversized,
    ))
    .expect("a child that was started");
    let oversized_record = env.control("oversized-child");
    assert_eq!(oversized_record.queue[0].root_user_evidence, None);
}

#[test]
fn manager_inspection_preserves_a_bounded_child_failure_reason() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "failed-child"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-id", "op-failed-child", 1);
    creating.created_child_id = Some(session("failed-child"));
    block_on(manager.execute(
        &harness.host(),
        &create_as("failing worker", Mode::OneOff, Some("fail safely")),
        &creating,
    ))
    .expect("a child that was started");

    env.write_control("failed-child", |record| {
        mark_failed(record, "provider_http_error: API request failed \u{b7} HTTP 502");
    });

    let reading = inspect_sections("failed-child", 10, &[InspectSection::Status, InspectSection::Messages]);
    let inspected = inspection(
        block_on(manager.execute(
            &harness.host(),
            &reading,
            &Context::new(session("parent-id"), UnixMillis::new(4)),
        ))
        .expect("a reading of the child"),
    );
    assert_eq!(inspected.status, Some(State::Failed));
    let failure = inspected.failure.as_ref().expect("a failure to report");
    assert_eq!(failure.work_item_id.as_str(), "op-failed-child");
    assert_eq!(
        failure.reason.as_str(),
        "provider_http_error: API request failed \u{b7} HTTP 502"
    );

    let reopened = env.reopened();
    let restarted = Manager::new(&reopened);
    let reloaded = inspection(
        block_on(restarted.execute(
            &harness.host(),
            &reading,
            &Context::new(session("parent-id"), UnixMillis::new(5)),
        ))
        .expect("a reading after a restart"),
    );
    assert_eq!(
        reloaded.failure.as_ref().map(|taken| taken.reason.as_str()),
        Some(failure.reason.as_str())
    );
}

#[test]
fn authenticated_milestone_uses_captured_work_contract_and_deduplicates_by_work_name() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id", "idle-child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    let announcing = Command::validated(CommandInput {
        create: Some(CreateInput {
            name: Some("worker".to_owned()),
            mode: Some(Mode::Persistent),
            prompt: Some("do work".to_owned()),
            notifications: Some(NotificationPolicyInput {
                milestones: vec!["halfway".to_owned()],
                ..NotificationPolicyInput::default()
            }),
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
    .expect("a create command");
    block_on(manager.execute(&harness.host(), &announcing, &creating)).expect("a child that was started");

    let started = env.control("child-id");
    let work_id = started.queue[0].id.clone();
    let policy = started.configuration.notifications.clone();
    env.write_ledger("child-id", |ledger| {
        ledger
            .upsert_work_notification(work_id.clone(), policy, UnixMillis::new(2))
            .expect("a policy the outbox accepts");
    });
    env.write_control("child-id", |record| {
        record.queue[0].status = QueueStatus::Running;
        record.state = State::Running;
        append_revision(
            record,
            &[TransitionInput {
                work_item_id: work_id.clone(),
                previous: Some(QueueStatus::Pending),
                current: QueueStatus::Running,
                reason: None,
            }],
            UnixMillis::new(2),
        )
        .expect("a revision that fits");
    });

    let halfway = milestone("halfway");
    let first = receipt(
        block_on(manager.execute(&harness.host(), &halfway, &context("child-id", "op-milestone", 3)))
            .expect("a milestone the child may emit"),
    );
    assert_eq!(first.code, OutcomeCode::MilestoneEmitted);

    let replayed = receipt(
        block_on(manager.execute(&harness.host(), &halfway, &context("child-id", "op-milestone", 4)))
            .expect("the answer the first call already got"),
    );
    assert_eq!(replayed.event_sequence, first.event_sequence);

    let same_name = receipt(
        block_on(manager.execute(&harness.host(), &halfway, &context("child-id", "op-milestone-other", 5)))
            .expect("a milestone already reported under this work"),
    );
    assert_eq!(same_name.event_sequence, first.event_sequence);

    let undeclared = block_on(manager.execute(
        &harness.host(),
        &milestone("done-ish"),
        &context("child-id", "op-undeclared", 6),
    ))
    .expect_err("a milestone nobody asked to be told about");
    assert_eq!(undeclared.code, FailureCode::UndeclaredMilestone);

    let from_root = block_on(manager.execute(&harness.host(), &halfway, &context("parent-id", "op-root-milestone", 7)))
        .expect_err("a milestone the parent cannot emit for its child");
    assert_eq!(from_root.code, FailureCode::InvalidMilestoneCaller);

    let mut idle = context("parent-id", "op-create-idle", 8);
    idle.created_child_id = Some(session("idle-child-id"));
    block_on(manager.execute(&harness.host(), &create("idle-worker", None), &idle)).expect("a child that was started");
    let no_work = block_on(manager.execute(
        &harness.host(),
        &halfway,
        &context("idle-child-id", "op-no-active-work", 9),
    ))
    .expect_err("a milestone about nothing");
    assert_eq!(no_work.code, FailureCode::NoActiveWork);
}

#[test]
fn child_to_parent_message_delivery_replays_without_transcript_mutation() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", None), &creating)).expect("a child that was started");

    let upward = send("parent-id", "child status");
    let first = receipt(
        block_on(manager.execute(&harness.host(), &upward, &context("child-id", "op-child-message", 2)))
            .expect("a turn that was queued"),
    );
    let replayed = receipt(
        block_on(manager.execute(&harness.host(), &upward, &context("child-id", "op-child-message", 99)))
            .expect("the answer the first call already got"),
    );
    assert_eq!(replayed.generation, first.generation);
    assert_eq!(replayed.event_sequence, first.event_sequence);

    let conflict = block_on(manager.execute(
        &harness.host(),
        &send("parent-id", "changed status"),
        &context("child-id", "op-child-message", 3),
    ))
    .expect_err("one name cannot stand for two different calls");
    assert_eq!(conflict.code, FailureCode::OperationConflict);

    let deliveries = communication_manager::Manager::new(&env.store);
    let consumer = ConsumerId::new("rust-parent-model").expect("a consumer name");
    let route = DeliveryRoute {
        owner_session_id: &session("child-id"),
        consumer_id: &consumer,
        target_session_id: &session("parent-id"),
    };
    assert_eq!(
        block_on(deliveries.prepare_parent_boundary(&harness.host(), route, ParentDeliveryState::Running, None,))
            .expect("a decision about a parent mid-turn"),
        BoundaryProjection::Wait
    );

    let page = block_on(deliveries.page(&harness.host(), route, None, PageLimit::new(10).expect("a page size")))
        .expect("a page of what the child produced");
    assert_eq!(page.deliveries.len(), 1);
    assert_eq!(page.deliveries[0].target_id, session("parent-id"));

    let boundary =
        block_on(deliveries.prepare_parent_boundary(&harness.host(), route, ParentDeliveryState::TurnBoundary, None))
            .expect("a decision about a parent between turns");
    let BoundaryProjection::Inject {
        context,
        acknowledgement,
        ..
    } = boundary
    else {
        panic!("a parent between turns takes the delivery in")
    };
    assert!(context.contains("child status"));

    block_on(deliveries.acknowledge_parent_boundary(&harness.host(), route, &acknowledgement))
        .expect("an acknowledgement the record issued");
    assert_eq!(
        block_on(deliveries.prepare_parent_boundary(&harness.host(), route, ParentDeliveryState::TurnBoundary, None,))
            .expect("a decision about a parent that has taken it in"),
        BoundaryProjection::Wait
    );

    let unread = block_on(deliveries.page(&harness.host(), route, None, PageLimit::new(10).expect("a page size")))
        .expect("a page the person has still not read");
    assert_eq!(unread.deliveries.len(), 1);
}

#[test]
fn parent_continuation_acknowledgement_survives_indeterminate_and_concurrent_exact_retries() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", None), &creating)).expect("a child that was started");

    let content = "x".repeat(MAX_MESSAGE_BYTES);
    let large = send("parent-id", &content);
    let sent = receipt(
        block_on(manager.execute(&harness.host(), &large, &context("child-id", "op-large-message", 2)))
            .expect("a turn that was queued"),
    );
    let retried = receipt(
        block_on(manager.execute(&harness.host(), &large, &context("child-id", "op-large-message", 3)))
            .expect("the answer the first call already got"),
    );
    assert_eq!(retried.generation, sent.generation);

    let mut changed = content;
    changed.pop();
    changed.push('y');
    let conflict = block_on(manager.execute(
        &harness.host(),
        &send("parent-id", &changed),
        &context("child-id", "op-large-message", 4),
    ))
    .expect_err("one name cannot stand for two different calls");
    assert_eq!(conflict.code, FailureCode::OperationConflict);

    let deliveries = communication_manager::Manager::new(&env.store);
    let consumer = ConsumerId::new("rust-parent-model").expect("a consumer name");
    let route = DeliveryRoute {
        owner_session_id: &session("child-id"),
        consumer_id: &consumer,
        target_session_id: &session("parent-id"),
    };
    let first = boundary(&harness, &deliveries, route);

    env.home.faults().fail_dir_sync();
    block_on(deliveries.acknowledge_parent_boundary(&harness.host(), route, &first))
        .expect_err("an acknowledgement that never reached the disk");
    env.home.faults().heal();
    block_on(deliveries.acknowledge_parent_boundary(&harness.host(), route, &first))
        .expect("the same acknowledgement, made again");

    let second = boundary(&harness, &deliveries, route);
    assert_eq!(second.start_offset, first.end_offset);

    let one = env.reopened();
    let other = env.reopened();
    for store in [&one, &other] {
        block_on(communication_manager::Manager::new(store).acknowledge_parent_boundary(
            &harness.host(),
            route,
            &second,
        ))
        .expect("an acknowledgement two runs may both make");
    }

    let third = boundary(&harness, &deliveries, route);
    assert_eq!(third.start_offset, second.end_offset);
    block_on(deliveries.acknowledge_parent_boundary(&harness.host(), route, &second))
        .expect("an acknowledgement already behind the cursor");
    let repeated = boundary(&harness, &deliveries, route);
    assert_eq!(repeated, third);
}

#[test]
fn durable_delivery_authorization_follows_detach_and_reparent_without_cross_target_acknowledgement() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-a", "parent-b", "child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-a", "create-child", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", None), &creating)).expect("a child that was started");
    block_on(manager.execute(
        &harness.host(),
        &send("parent-a", "for a"),
        &context("child-id", "send-a", 2),
    ))
    .expect("a turn that was queued");

    let deliveries = communication_manager::Manager::new(&env.store);
    let consumer = ConsumerId::new("rust-parent-model").expect("a consumer name");
    let one = PageLimit::new(1).expect("a page size");
    let to_a = DeliveryRoute {
        owner_session_id: &session("child-id"),
        consumer_id: &consumer,
        target_session_id: &session("parent-a"),
    };
    let page_a =
        block_on(deliveries.page(&harness.host(), to_a, None, one)).expect("a page of what the child produced");
    assert_eq!(page_a.deliveries.len(), 1);

    relationship(
        &harness,
        &manager,
        "parent-a",
        "detach-child",
        RelationshipAction::Detach,
        "child-id",
        None,
    );
    assert_eq!(
        block_on(deliveries.page(&harness.host(), to_a, None, one))
            .expect_err("a parent the child is no longer under cannot read what it produced"),
        communication_manager::Error::InvalidRequest
    );

    relationship(
        &harness,
        &manager,
        "parent-b",
        "attach-child-b",
        RelationshipAction::Attach,
        "child-id",
        Some("parent-b"),
    );
    block_on(manager.execute(
        &harness.host(),
        &send("parent-b", "for b"),
        &context("child-id", "send-b", 3),
    ))
    .expect("a turn that was queued");

    let restarted = env.reopened();
    let after = communication_manager::Manager::new(&restarted);
    let to_b = DeliveryRoute {
        owner_session_id: &session("child-id"),
        consumer_id: &consumer,
        target_session_id: &session("parent-b"),
    };
    let page_b = block_on(after.page(&harness.host(), to_b, None, one)).expect("a page of what the child produced");
    assert_eq!(page_b.deliveries.len(), 1);
    assert_eq!(
        block_on(after.acknowledge(&harness.host(), to_b, page_a.through_sequence))
            .expect_err("a cursor one target issued does not move another target's reader"),
        communication_manager::Error::InvalidRequest
    );
    block_on(after.acknowledge(&harness.host(), to_b, page_b.through_sequence)).expect("a cursor this target issued");
}

#[test]
fn delivery_page_and_parent_boundary_revalidate_relationship_under_ordered_locks() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-a", "parent-b", "race-child"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-a", "create-race-child", 1);
    creating.created_child_id = Some(session("race-child"));
    block_on(manager.execute(&harness.host(), &create("race", None), &creating)).expect("a child that was started");
    block_on(manager.execute(
        &harness.host(),
        &send("parent-a", "before relationship change"),
        &context("race-child", "race-delivery", 2),
    ))
    .expect("a turn that was queued");

    let deliveries = communication_manager::Manager::new(&env.store);
    let surface = ConsumerId::new("human-surface").expect("a consumer name");
    let model = ConsumerId::new("rust-parent-model").expect("a consumer name");
    let to_a = DeliveryRoute {
        owner_session_id: &session("race-child"),
        consumer_id: &surface,
        target_session_id: &session("parent-a"),
    };
    let ten = PageLimit::new(10).expect("a page size");
    assert_eq!(
        block_on(deliveries.page(&harness.host(), to_a, None, ten))
            .expect("a page the parent may read")
            .deliveries
            .len(),
        1
    );

    env.write_control("race-child", |record| {
        record.parent_id = Some(session("parent-b"));
    });
    assert_eq!(
        block_on(deliveries.page(&harness.host(), to_a, None, ten))
            .expect_err("the relationship the reader locked is the one that decides"),
        communication_manager::Error::InvalidRequest
    );

    let to_b = DeliveryRoute {
        owner_session_id: &session("race-child"),
        consumer_id: &model,
        target_session_id: &session("parent-b"),
    };
    env.write_control("race-child", |record| {
        record.parent_id = None;
    });
    assert_eq!(
        block_on(deliveries.prepare_parent_boundary(&harness.host(), to_b, ParentDeliveryState::TurnBoundary, None,))
            .expect_err("the relationship the reader locked is the one that decides"),
        communication_manager::Error::InvalidRequest
    );
}

#[test]
fn detach_and_reparent_reject_running_or_approval_blocked_work() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-a", "parent-b", "child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-a", "create-active", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", Some("work")), &creating))
        .expect("a child that was started");

    env.write_control("child-id", |record| {
        start_first_work(record, UnixMillis::new(2));
    });
    let detaching = Command::validated(CommandInput {
        relationship: Some(RelationshipInput {
            action: RelationshipAction::Detach,
            id: "child-id".to_owned(),
            parent_id: None,
        }),
        ..CommandInput::default()
    })
    .expect("a relationship command");
    let running = block_on(manager.execute(&harness.host(), &detaching, &context("parent-a", "detach-running", 3)))
        .expect_err("a child in the middle of work does not move");
    assert_eq!(running.code, FailureCode::InvalidState);

    env.write_control("child-id", |record| {
        let work_id = record.queue[0].id.clone();
        assert_eq!(
            await_approval(record, &work_id, UnixMillis::new(4)).expect("a revision that fits"),
            ApprovalTransition::Changed
        );
    });
    let reparenting = Command::validated(CommandInput {
        relationship: Some(RelationshipInput {
            action: RelationshipAction::Reparent,
            id: "child-id".to_owned(),
            parent_id: Some("parent-b".to_owned()),
        }),
        ..CommandInput::default()
    })
    .expect("a relationship command");
    let mut moving = context("parent-a", "reparent-awaiting", 5);
    moving.relationship_authorization = RelationshipAuthorization::Direct;
    let blocked = block_on(manager.execute(&harness.host(), &reparenting, &moving))
        .expect_err("a child waiting on an answer does not move");
    assert_eq!(blocked.code, FailureCode::InvalidState);
}

#[test]
fn stored_snapshot_polling_uses_fake_clock_coalesces_ticks_and_stops_without_model_work() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);

    let reporting = NotificationPolicyInput {
        report_interval_ms: Some(100),
        report_duration_ms: Some(350),
        stop_conditions: vec![StopCondition::Terminal, StopCondition::DurationElapsed],
        ..NotificationPolicyInput::default()
    };
    let announcing = Command::validated(CommandInput {
        create: Some(CreateInput {
            name: Some("worker".to_owned()),
            mode: Some(Mode::Persistent),
            prompt: Some("work".to_owned()),
            notifications: Some(reporting),
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
    .expect("a create command");
    let mut creating = context("parent-id", "op-create", 0);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &announcing, &creating)).expect("a child that was started");

    let child = session("child-id");
    let work = OperationId::new("op-create").expect("an operation id");
    let deliveries = communication_manager::Manager::new(&env.store);
    let policy = env.control("child-id").configuration.notifications.clone();
    assert_eq!(
        block_on(deliveries.capture_work_policy(&harness.host(), &child, &work, policy, UnixMillis::new(0),))
            .expect("a policy the outbox accepts"),
        Some(UnixMillis::new(100))
    );

    env.write_control("child-id", |record| {
        start_first_work(record, UnixMillis::new(1));
    });

    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(99))).expect("a turn of the clock"),
        PollOutcome::Pending(UnixMillis::new(100))
    );
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(100))).expect("a turn of the clock"),
        PollOutcome::Emitted {
            coalesced_ticks: 1,
            next_check_ms: Some(UnixMillis::new(200)),
        }
    );

    let restarted = env.reopened();
    let after = communication_manager::Manager::new(&restarted);
    assert_eq!(
        block_on(after.poll(&harness.host(), &child, &work, UnixMillis::new(320))).expect("a turn of the clock"),
        PollOutcome::Emitted {
            coalesced_ticks: 2,
            next_check_ms: Some(UnixMillis::new(350)),
        }
    );
    assert_eq!(
        block_on(after.poll(&harness.host(), &child, &work, UnixMillis::new(350))).expect("a turn of the clock"),
        PollOutcome::Stopped
    );
    assert_eq!(
        block_on(after.poll(&harness.host(), &child, &work, UnixMillis::new(900))).expect("a turn of the clock"),
        PollOutcome::Inactive
    );

    assert_eq!(env.ledger("child-id").work_notifications().len(), 0);

    let consumer = ConsumerId::new("parent-ui").expect("a consumer name");
    let route = DeliveryRoute {
        owner_session_id: &child,
        consumer_id: &consumer,
        target_session_id: &session("parent-id"),
    };
    let page = block_on(deliveries.page(&harness.host(), route, None, PageLimit::new(10).expect("a page size")))
        .expect("a page of what the child reported");
    assert_eq!(page.deliveries.len(), 2);
    assert_eq!(
        page.deliveries[0].id,
        stable_interval_delivery_id(child.as_str(), work.as_str(), 100)
    );
    assert_eq!(
        page.deliveries[1].id,
        stable_interval_delivery_id(child.as_str(), work.as_str(), 200)
    );
    let DeliveryPayload::Interval { coalesced_ticks, .. } = &page.deliveries[1].payload else {
        panic!("an interval report is what a poll appends")
    };
    assert_eq!(coalesced_ticks.get(), 2);
}

#[test]
fn competing_policy_admissions_cannot_cross_the_capacity_budget() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["thread-capacity-child"]);
    env.write_ledger("thread-capacity-child", |ledger| {
        for index in 0..MAX_ACTIVE_WORK_NOTIFICATIONS - 1 {
            ledger
                .upsert_work_notification(
                    OperationId::new(format!("capacity-seed-{index}")).expect("an operation id"),
                    reporting_every_millisecond(),
                    UnixMillis::new(i64::try_from(index).expect("the count fits a moment")),
                )
                .expect("a seeded work notification");
        }
    });

    let first = env.reopened();
    let second = env.reopened();
    assert_eq!(
        admit_capacity_policy(&harness, &first, "thread-capacity-child", "thread-capacity-a"),
        Ok(())
    );
    assert_eq!(
        admit_capacity_policy(&harness, &second, "thread-capacity-child", "thread-capacity-b"),
        Err(MutationError::CapacityExceeded)
    );
    assert_eq!(
        env.ledger("thread-capacity-child").work_notifications().len(),
        MAX_ACTIVE_WORK_NOTIFICATIONS
    );
}

#[test]
fn competing_interval_polls_append_one_durable_delivery() {
    let harness = Harness::new();
    let env = setup_running_interval_work(&harness, "thread-poll-child", "thread-work");
    let child = session("thread-poll-child");
    let work = OperationId::new("thread-work").expect("an operation id");

    let first = env.reopened();
    let second = env.reopened();
    let mut outcomes = [
        block_on(communication_manager::Manager::new(&first).poll(
            &harness.host(),
            &child,
            &work,
            UnixMillis::new(100),
        ))
        .expect("a turn of the clock"),
        block_on(communication_manager::Manager::new(&second).poll(
            &harness.host(),
            &child,
            &work,
            UnixMillis::new(100),
        ))
        .expect("a turn of the clock"),
    ];
    outcomes.sort_by_key(|outcome| match outcome {
        PollOutcome::Emitted { .. } => 1,
        PollOutcome::Pending(_) => 2,
        PollOutcome::Inactive | PollOutcome::Stopped => 3,
    });
    assert_eq!(
        outcomes,
        [
            PollOutcome::Emitted {
                coalesced_ticks: 1,
                next_check_ms: Some(UnixMillis::new(200)),
            },
            PollOutcome::Pending(UnixMillis::new(200)),
        ]
    );

    let consumer = ConsumerId::new("thread-human").expect("a consumer name");
    let route = DeliveryRoute {
        owner_session_id: &child,
        consumer_id: &consumer,
        target_session_id: &session("interval-parent"),
    };
    let page = block_on(communication_manager::Manager::new(&env.store).page(
        &harness.host(),
        route,
        None,
        PageLimit::new(10).expect("a page size"),
    ))
    .expect("a page of what the child reported");
    assert_eq!(page.deliveries.len(), 1);
}

#[test]
fn durable_interval_poll_stops_and_compacts_a_terminal_work_policy() {
    let harness = Harness::new();
    let env = setup_running_interval_work(&harness, "terminal-poll-child", "terminal-work");
    env.write_control("terminal-poll-child", |record| {
        finish_first_work(record, QueueStatus::Completed, State::Idle, UnixMillis::new(50));
    });

    let deliveries = communication_manager::Manager::new(&env.store);
    let child = session("terminal-poll-child");
    let work = OperationId::new("terminal-work").expect("an operation id");
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(100))).expect("a turn of the clock"),
        PollOutcome::Stopped
    );
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(101))).expect("a turn of the clock"),
        PollOutcome::Inactive
    );
    assert_eq!(env.ledger("terminal-poll-child").work_notifications().len(), 0);
}

#[test]
fn durable_interval_poll_compacts_policy_after_authoritative_work_eviction() {
    let harness = Harness::new();
    let env = setup_running_interval_work(&harness, "evicted-poll-child", "evicted-work");
    env.write_control("evicted-poll-child", |record| {
        finish_first_work(record, QueueStatus::Completed, State::Idle, UnixMillis::new(50));
        record.queue.clear();
        record.queue_evicted = true;
    });

    let deliveries = communication_manager::Manager::new(&env.store);
    let child = session("evicted-poll-child");
    let work = OperationId::new("evicted-work").expect("an operation id");
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(100))).expect("a turn of the clock"),
        PollOutcome::Stopped
    );
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(101))).expect("a turn of the clock"),
        PollOutcome::Inactive
    );
    let ledger = env.ledger("evicted-poll-child");
    assert_eq!(ledger.work_notifications().len(), 0);
    assert_eq!(ledger.deliveries().len(), 0);
}

#[test]
fn interval_poll_lock_contention_and_indeterminate_commit_retry_do_not_lose_or_duplicate() {
    let harness = Harness::new();
    let env = setup_running_interval_work(&harness, "retry-poll-child", "retry-work");
    let child = session("retry-poll-child");
    let work = OperationId::new("retry-work").expect("an operation id");
    let deliveries = communication_manager::Manager::new(&env.store);

    let holder = env.reopened();
    let mut held =
        block_on(holder.open_subagent_control_writable(&child)).expect("a writable hold on the subagent branch");
    let mut outbox = communication_store::Store::new(&mut held, child.clone());
    let contended = block_on(outbox.acquire_lock(harness.clock.as_ref(), harness.timer.as_ref(), &harness.cancel))
        .expect("the writer's lock");
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(100))),
        Err(communication_manager::Error::LockBusy)
    );
    drop(contended);

    env.home.faults().fail_dir_sync();
    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(100))),
        Err(communication_manager::Error::CommitIndeterminate)
    );
    env.home.faults().heal();

    assert_eq!(
        block_on(deliveries.poll(&harness.host(), &child, &work, UnixMillis::new(100))).expect("a turn of the clock"),
        PollOutcome::Pending(UnixMillis::new(200))
    );

    let consumer = ConsumerId::new("retry-human").expect("a consumer name");
    let route = DeliveryRoute {
        owner_session_id: &child,
        consumer_id: &consumer,
        target_session_id: &session("interval-parent"),
    };
    let page = block_on(deliveries.page(&harness.host(), route, None, PageLimit::new(10).expect("a page size")))
        .expect("a page of what the child reported");
    assert_eq!(page.deliveries.len(), 1);
    assert_eq!(
        page.deliveries[0].id,
        stable_interval_delivery_id(child.as_str(), work.as_str(), 100)
    );
}

#[test]
fn communication_admission_indeterminate_retry_is_exact_and_does_not_double_admit() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["retry-admission-child"]);
    let child = session("retry-admission-child");
    let input = DeliveryInput {
        id: OperationId::new("retry-admission-delivery").expect("an operation id"),
        source_id: child.clone(),
        target_id: session("parent-id"),
        work_id: None,
        operation_id: None,
        operation_identity_admitted: false,
        timestamp_ms: UnixMillis::new(1),
        payload: DeliveryPayload::Message(DeliveryContent::new("exactly once").expect("a message that fits")),
    };
    let deliveries = communication_manager::Manager::new(&env.store);

    materialize_outbox_lock(&harness, &env.store, "retry-admission-child");
    env.home.faults().fail_dir_sync();
    assert_eq!(
        block_on(deliveries.publish(&harness.host(), &child, input.clone())),
        Err(communication_manager::Error::CommitIndeterminate)
    );
    env.home.faults().heal();

    assert_eq!(
        block_on(deliveries.publish(&harness.host(), &child, input)).expect("the same delivery, asked for again"),
        AppendResult::Duplicate(1)
    );
    let ledger = env.ledger("retry-admission-child");
    assert_eq!(ledger.deliveries().len(), 1);
    assert_eq!(ledger.generation(), 1);
    assert_eq!(ledger.next_sequence().get(), 2);
}

#[test]
fn durable_approval_registry_commits_root_grant_before_resolving_child_request() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", Some("do work")), &creating))
        .expect("a child that was started");

    env.write_control("child-id", |record| {
        start_first_work(record, UnixMillis::new(2));
        let work_id = record.queue[0].id.clone();
        assert_eq!(
            await_approval(record, &work_id, UnixMillis::new(3)).expect("a revision that fits"),
            ApprovalTransition::Changed
        );
    });

    let host = harness.host();
    let persistence = DurableRegistry::new(&env.store, &host);
    let grants = AdmissionGrants::new(vec![SessionGrant::new("bash", "git status")]).expect("one grant");
    let tool_approval = ApprovalInput {
        id: OperationId::new("approval-tool").expect("an operation id"),
        child_id: session("child-id"),
        root_id: session("parent-id"),
        subject: ApprovalSubject::Tool {
            work_id: OperationId::new("op-create").expect("an operation id"),
            command: None,
            repository_git_programs: None,
            file: None,
            grants: grants.clone(),
        },
        prepared_fingerprint: PreparedFingerprint::from_hash(ContentHash::from_bytes([9; 32])),
        label: DeliveryContent::new("run git status").expect("a label that fits"),
        explanation: Some(DeliveryContent::new("requires human review").expect("an explanation")),
        created_at_ms: UnixMillis::new(3),
    };
    block_on(persistence.register(PersistedApproval {
        input: &tool_approval,
        operation_identity_admitted: true,
    }))
    .expect("an approval that was written down");
    let retried = ApprovalInput {
        created_at_ms: UnixMillis::new(30),
        ..tool_approval.clone()
    };
    block_on(persistence.register(PersistedApproval {
        input: &retried,
        operation_identity_admitted: true,
    }))
    .expect("the same approval, asked for again");
    block_on(persistence.commit_response(
        &ApprovalResponse {
            request_id: OperationId::new("approval-tool").expect("an operation id"),
            child_id: session("child-id"),
            decision: PromptAnswer::Always,
            timestamp_ms: UnixMillis::new(4),
        },
        tool_approval.identity_fingerprint(),
    ))
    .expect("an answer that was written down");

    let root = env.ledger("parent-id");
    assert_eq!(root.authority_generation(), 1);
    assert_eq!(root.authority_grants().grants().len(), 1);
    assert_eq!(root.authority_grants().grants()[0].pattern.as_str(), "git status");

    let once_approval = ApprovalInput {
        id: OperationId::new("approval-once").expect("an operation id"),
        prepared_fingerprint: PreparedFingerprint::from_hash(ContentHash::from_bytes([8; 32])),
        label: DeliveryContent::new("run once").expect("a label that fits"),
        explanation: None,
        created_at_ms: UnixMillis::new(5),
        ..tool_approval.clone()
    };
    block_on(persistence.register(PersistedApproval {
        input: &once_approval,
        operation_identity_admitted: true,
    }))
    .expect("an approval that was written down");
    block_on(persistence.commit_response(
        &ApprovalResponse {
            request_id: OperationId::new("approval-once").expect("an operation id"),
            child_id: session("child-id"),
            decision: PromptAnswer::Once,
            timestamp_ms: UnixMillis::new(6),
        },
        once_approval.identity_fingerprint(),
    ))
    .expect("an answer that was written down");
    let after_once = env.ledger("parent-id");
    assert_eq!(after_once.authority_generation(), 1);
    assert_eq!(after_once.authority_grants().grants().len(), 1);

    let mut child_ledger = env.ledger("child-id");
    assert_eq!(
        child_ledger
            .find_approval(&OperationId::new("approval-tool").expect("an operation id"))
            .expect("the approval that was answered")
            .status(),
        ApprovalStatus::AllowedAlways
    );
    let resumed = env.control("child-id");
    assert_eq!(resumed.state, State::Running);
    assert_eq!(resumed.queue[0].status, QueueStatus::Running);
    let EventKind::WorkTransition { current, .. } = &resumed.events[resumed.events.len() - 1].kind else {
        panic!("a resumed turn is what the last event records")
    };
    assert_eq!(*current, QueueStatus::Running);

    let relationship_approval = ApprovalInput {
        id: OperationId::new("approval-relationship").expect("an operation id"),
        child_id: session("child-id"),
        root_id: session("parent-id"),
        subject: ApprovalSubject::Relationship(
            RelationshipApproval::new(
                RelationshipAction::Reparent,
                session("parent-id"),
                OperationId::new("relationship-operation").expect("an operation id"),
            )
            .expect("a change somebody can approve"),
        ),
        prepared_fingerprint: PreparedFingerprint::of_relationship(
            RelationshipAction::Reparent,
            "child-id",
            "parent-id",
            "relationship-operation",
        ),
        label: DeliveryContent::new("attach child").expect("a label that fits"),
        explanation: None,
        created_at_ms: UnixMillis::new(7),
    };
    block_on(persistence.register(PersistedApproval {
        input: &relationship_approval,
        operation_identity_admitted: false,
    }))
    .expect("an approval that was written down");
    block_on(persistence.commit_response(
        &ApprovalResponse {
            request_id: OperationId::new("approval-relationship").expect("an operation id"),
            child_id: session("child-id"),
            decision: PromptAnswer::Once,
            timestamp_ms: UnixMillis::new(8),
        },
        relationship_approval.identity_fingerprint(),
    ))
    .expect("an answer that was written down");

    let partial = ApprovalInput {
        id: OperationId::new("approval-partial").expect("an operation id"),
        child_id: session("child-id"),
        root_id: session("parent-id"),
        subject: ApprovalSubject::Tool {
            work_id: OperationId::new("op-create").expect("an operation id"),
            command: None,
            repository_git_programs: None,
            file: None,
            grants: AdmissionGrants::new(Vec::new()).expect("no grants at all"),
        },
        prepared_fingerprint: PreparedFingerprint::from_hash(ContentHash::from_bytes([6; 32])),
        label: DeliveryContent::new("partially committed response").expect("a label that fits"),
        explanation: None,
        created_at_ms: UnixMillis::new(9),
    };
    env.write_control("child-id", |record| {
        let work_id = record.queue[0].id.clone();
        assert_eq!(
            await_approval(record, &work_id, UnixMillis::new(9)).expect("a revision that fits"),
            ApprovalTransition::Changed
        );
    });
    env.write_ledger("child-id", |ledger| {
        assert_eq!(
            ledger
                .register_approval(partial.clone())
                .expect("an approval that fits"),
            RegisterApproval::Registered
        );
        ledger
            .apply_approval_decision(&partial.id, ApprovalDecision::AcceptOnce, UnixMillis::new(10))
            .expect("an answer the record takes");
    });

    block_on(persistence.commit_response(
        &ApprovalResponse {
            request_id: OperationId::new("approval-partial").expect("an operation id"),
            child_id: session("child-id"),
            decision: PromptAnswer::Once,
            timestamp_ms: UnixMillis::new(11),
        },
        partial.identity_fingerprint(),
    ))
    .expect("an answer that was written down");
    let reconciled = env.control("child-id");
    assert_eq!(reconciled.state, State::Running);
    assert_eq!(reconciled.queue[0].status, QueueStatus::Running);
}

#[test]
fn relationship_approval_remains_distinct_and_can_authorize_a_detached_chat() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "other-parent-id", "detached-child-id"]);
    let manager = Manager::new(&env.store);
    let mut creating = context("parent-id", "op-create-detached", 1);
    creating.created_child_id = Some(session("detached-child-id"));
    block_on(manager.execute(&harness.host(), &create("detached", None), &creating)).expect("a child that was started");
    let detached = block_on(manager.execute(
        &harness.host(),
        &relationship_command(RelationshipAction::Detach, "detached-child-id", None),
        &context("parent-id", "op-detach", 2),
    ))
    .expect("a child that was let go of");
    assert_eq!(receipt(detached).code, OutcomeCode::RelationshipChanged);

    let host = harness.host();
    let persistence = DurableRegistry::new(&env.store, &host);
    let attach_approval = relationship_approval_input(RelationshipApprovalRequest {
        id: "relationship-attach-approval",
        action: RelationshipAction::Attach,
        child_id: "detached-child-id",
        prospective_parent_id: "parent-id",
        operation_id: "op-approved-attach",
        label: "attach detached chat",
        created_at: 3,
    });
    approve_once(&persistence, &attach_approval, 4);
    let approval_id = OperationId::new("relationship-attach-approval").expect("an operation id");
    let mut child_ledger = env.ledger("detached-child-id");
    let registered = child_ledger
        .find_approval(&approval_id)
        .expect("the approval that was answered");
    assert_eq!(registered.kind(), ApprovalKind::Relationship);
    assert_eq!(registered.status(), ApprovalStatus::AllowedOnce);

    let attach = relationship_command(RelationshipAction::Attach, "detached-child-id", Some("parent-id"));
    let mut attaching = context("parent-id", "op-approved-attach", 5);
    attaching.relationship_authorization = RelationshipAuthorization::Approval(approval_id.clone());
    let attached =
        block_on(manager.execute(&harness.host(), &attach, &attaching)).expect("a child that was taken back");
    let landed = receipt(attached);
    assert_eq!(landed.code, OutcomeCode::RelationshipChanged);

    let mut replaying = context("parent-id", "op-approved-attach", 6);
    replaying.relationship_authorization = RelationshipAuthorization::Approval(approval_id.clone());
    let replayed =
        block_on(manager.execute(&harness.host(), &attach, &replaying)).expect("the same attach, asked for again");
    assert_eq!(receipt(replayed).event_sequence, landed.event_sequence);

    let mut different = context("parent-id", "op-approved-attach", 6);
    different.relationship_authorization =
        RelationshipAuthorization::Approval(OperationId::new("different-approval").expect("an operation id"));
    assert_eq!(
        block_on(manager.execute(&harness.host(), &attach, &different))
            .expect_err("one operation stands on one approval")
            .code,
        FailureCode::OperationConflict
    );

    let mut reusing = context("parent-id", "op-reuse-approval", 7);
    reusing.relationship_authorization = RelationshipAuthorization::Approval(approval_id.clone());
    assert_eq!(
        block_on(manager.execute(&harness.host(), &attach, &reusing))
            .expect_err("one approval authorizes one operation")
            .code,
        FailureCode::OperationConflict
    );

    let elsewhere = relationship_command(
        RelationshipAction::Reparent,
        "detached-child-id",
        Some("other-parent-id"),
    );
    let mut moving = context("parent-id", "op-approved-attach", 8);
    moving.relationship_authorization = RelationshipAuthorization::Approval(approval_id.clone());
    assert_eq!(
        block_on(manager.execute(&harness.host(), &elsewhere, &moving))
            .expect_err("an approval does not carry to another request")
            .code,
        FailureCode::OperationConflict
    );
    assert_eq!(
        env.ledger("detached-child-id")
            .find_approval(&approval_id)
            .expect("the approval that was spent")
            .status(),
        ApprovalStatus::Consumed
    );

    let reparent_approval = relationship_approval_input(RelationshipApprovalRequest {
        id: "relationship-reparent-approval",
        action: RelationshipAction::Reparent,
        child_id: "detached-child-id",
        prospective_parent_id: "other-parent-id",
        operation_id: "op-approved-reparent",
        label: "reparent detached chat",
        created_at: 9,
    });
    approve_once(&persistence, &reparent_approval, 10);
    let reparent_id = OperationId::new("relationship-reparent-approval").expect("an operation id");
    let mut reparenting = context("parent-id", "op-approved-reparent", 11);
    reparenting.relationship_authorization = RelationshipAuthorization::Approval(reparent_id.clone());
    env.home.faults().fail_dir_sync_at(2);
    let reparented = block_on(manager.execute(&harness.host(), &elsewhere, &reparenting)).expect("a child that moved");
    let moved = receipt(reparented);
    assert_eq!(moved.code, OutcomeCode::RelationshipChanged);

    let restarted_store = env.reopened();
    let restarted = Manager::new(&restarted_store);
    let mut after_restart = context("parent-id", "op-approved-reparent", 12);
    after_restart.relationship_authorization = RelationshipAuthorization::Approval(reparent_id.clone());
    let after = block_on(restarted.execute(&harness.host(), &elsewhere, &after_restart))
        .expect("the same reparent, asked for again");
    assert_eq!(receipt(after).event_sequence, moved.event_sequence);
    assert_eq!(
        env.ledger("detached-child-id")
            .find_approval(&reparent_id)
            .expect("the approval that was spent")
            .status(),
        ApprovalStatus::Consumed
    );
}

/// A host that answers with one tool, one integration and one rule.
///
/// Here the implementor is its own context, and the two things a test moves (the generation and
/// whether the rule denies) sit behind the shared cell an `&self` resolver can reach.
#[derive(Debug, Default)]
struct CountingHost {
    deny: Mutex<bool>,
    calls: Mutex<usize>,
}

impl CountingHost {
    fn calls(&self) -> usize {
        *self.calls.lock().expect("no test panics while holding this")
    }

    fn start_denying(&self) {
        *self.deny.lock().expect("no test panics while holding this") = true;
    }
}

impl HostResolver for CountingHost {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        *self.calls.lock().expect("no test panics while holding this") += 1;
        let denying = *self.deny.lock().expect("no test panics while holding this");
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: vec![tool("run_command")],
            integrations: vec![tool("mcp:test")],
            rules: PermissionRuleSet::new(vec![PermissionRule {
                permission: "bash".into(),
                pattern: "git status".into(),
                action: if denying {
                    PermissionAction::Deny
                } else {
                    PermissionAction::Ask
                },
                fix: None,
            }]),
            grants: SessionGrants::new(),
            permission_state: SessionPermissions::new(),
            mcp_view: None,
        }))
    }
}

#[test]
fn live_authority_resolver_refreshes_deny_rules_before_the_next_child_action() {
    let harness = Harness::new();
    let env = Env::holding_with(
        &harness,
        &["parent-id", "child-id", "sibling-id", "other-root-id", "other-child-id"],
    );
    let manager = Manager::new(&env.store);
    for (actor, operation, child, name) in [
        ("parent-id", "op-create", "child-id", "worker"),
        ("parent-id", "op-create-sibling", "sibling-id", "sibling"),
        ("other-root-id", "op-create-other", "other-child-id", "other"),
    ] {
        let mut creating = context(actor, operation, 1);
        creating.created_child_id = Some(session(child));
        block_on(manager.execute(&harness.host(), &create_asking(name, PermissionMode::Auto), &creating))
            .expect("a child that was started");
    }

    env.write_ledger("parent-id", |ledger| {
        assert!(
            ledger
                .apply_always_grants(
                    &AdmissionGrants::new(vec![SessionGrant::new("run_command", "git status")]).expect("one grant"),
                )
                .expect("a grant the record takes")
        );
    });

    let host = CountingHost::default();
    let resolver = authority::Resolver::new(&env.store, &host);
    let run_command = tool("run_command");
    let git_status = CallTarget::new("git status");
    let root = PermissionWorkspaceRoot::new("/projects/trogonai").expect("an absolute root");

    let first = block_on(resolver.resolve(&session("child-id"))).expect("what a child may do");
    assert_eq!(first.view().permission_mode, PermissionMode::Auto);
    assert_eq!(first.view().tools[0], run_command);
    assert_eq!(first.view().integrations[0], tool("mcp:test"));
    assert_eq!(
        first.view().decide(&root, &run_command, &git_status, TargetKind::None),
        ToolAuthorityDecision::Allow
    );

    let sibling = block_on(resolver.resolve(&session("sibling-id"))).expect("what a child may do");
    assert_eq!(sibling.root_id(), &session("parent-id"));
    assert_eq!(
        sibling
            .view()
            .decide(&root, &run_command, &git_status, TargetKind::None),
        ToolAuthorityDecision::Allow
    );

    let unrelated = block_on(resolver.resolve(&session("other-child-id"))).expect("what a child may do");
    assert_eq!(unrelated.root_id(), &session("other-root-id"));
    assert_eq!(
        unrelated
            .view()
            .decide(&root, &run_command, &git_status, TargetKind::None),
        ToolAuthorityDecision::Ask
    );

    let mut moving = context("parent-id", "op-reparent-sibling", 2);
    moving.relationship_authorization = RelationshipAuthorization::Direct;
    block_on(manager.execute(
        &harness.host(),
        &relationship_command(RelationshipAction::Reparent, "sibling-id", Some("other-root-id")),
        &moving,
    ))
    .expect("a child that moved");
    let moved = block_on(resolver.resolve(&session("sibling-id"))).expect("what a child may do");
    assert_eq!(moved.root_id(), &session("other-root-id"));
    assert_ne!(sibling.generation(), moved.generation());
    assert_eq!(
        moved.view().decide(&root, &run_command, &git_status, TargetKind::None),
        ToolAuthorityDecision::Ask
    );

    host.start_denying();
    let refreshed = block_on(resolver.resolve(&session("child-id"))).expect("what a child may do");
    assert_ne!(first.generation(), refreshed.generation());
    assert_eq!(
        refreshed
            .view()
            .decide(&root, &run_command, &git_status, TargetKind::None),
        ToolAuthorityDecision::Deny
    );
    assert_eq!(host.calls(), 5);
}

#[test]
fn manager_snapshot_owns_bounded_empty_and_nested_tree_pages() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-a", "child-b", "child-c"]);
    let manager = Manager::new(&env.store);

    let empty = block_on(manager.snapshot(&harness.host(), &paging("root-id", 2))).expect("a page of the tree");
    assert!(empty.nodes.is_empty());
    assert_eq!(empty.next_cursor, None);

    for (operation, action, child, parent) in [
        ("attach-a", RelationshipAction::Attach, "child-a", Some("root-id")),
        ("attach-b", RelationshipAction::Attach, "child-b", Some("child-a")),
        ("attach-c", RelationshipAction::Attach, "child-c", Some("root-id")),
    ] {
        execute_relationship(&harness, &manager, "root-id", operation, action, child, parent);
    }

    let first = block_on(manager.snapshot(&harness.host(), &paging("root-id", 2))).expect("a page of the tree");
    assert_eq!(first.nodes.len(), 2);
    assert_eq!(first.nodes[0].child_id, session("child-a"));
    assert_eq!(first.nodes[0].depth, 0);
    assert_eq!(first.nodes[1].child_id, session("child-b"));
    assert_eq!(first.nodes[1].depth, 1);
    assert!(first.next_cursor.is_some());

    let mut resuming = paging("root-id", 2);
    resuming.cursor = first.next_cursor.clone();
    let second = block_on(manager.snapshot(&harness.host(), &resuming)).expect("a page of the tree");
    assert_eq!(second.nodes.len(), 1);
    assert_eq!(second.nodes[0].child_id, session("child-c"));
    assert_eq!(second.nodes[0].depth, 0);
    assert!(second.page_cursor.is_some());

    let mut anchoring = paging("root-id", 2);
    anchoring.anchor_id = Some(session("child-c"));
    let anchored = block_on(manager.snapshot(&harness.host(), &anchoring)).expect("a page of the tree");
    assert_eq!(anchored.nodes.len(), 1);
    assert_eq!(anchored.nodes[0].child_id, session("child-c"));
    assert!(anchored.page_cursor.is_some());

    execute_relationship(
        &harness,
        &manager,
        "root-id",
        "reparent-b",
        RelationshipAction::Reparent,
        "child-b",
        Some("child-c"),
    );
    let stale = block_on(manager.snapshot(&harness.host(), &resuming)).expect("a page of the tree");
    assert!(stale.restart_required);
    assert!(stale.nodes.is_empty());

    execute_relationship(
        &harness,
        &manager,
        "root-id",
        "detach-a",
        RelationshipAction::Detach,
        "child-a",
        None,
    );
    let updated = block_on(manager.snapshot(&harness.host(), &paging("root-id", 10))).expect("a page of the tree");
    assert_eq!(updated.nodes.len(), 2);
    assert_eq!(updated.nodes[0].child_id, session("child-c"));
    assert_eq!(updated.nodes[1].child_id, session("child-b"));
    assert_eq!(updated.nodes[1].depth, 1);
}

#[test]
fn manager_snapshot_bounds_discovery_before_tree_pagination() {
    let harness = Harness::new();
    let children: Vec<String> = (0..=MAX_CANDIDATE_READS)
        .map(|index| format!("child-{index:04}"))
        .collect();
    let ordinary: Vec<String> = (0..=RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT)
        .map(|index| format!("ordinary-{index:04}"))
        .collect();
    let mut names = vec!["root-id".to_owned()];
    names.extend(children.iter().cloned());
    names.extend(ordinary.iter().cloned());
    let env = Env::holding_with(&harness, &names.iter().map(String::as_str).collect::<Vec<_>>());
    let manager = Manager::new(&env.store);
    for (index, child) in children.iter().enumerate() {
        execute_relationship(
            &harness,
            &manager,
            "root-id",
            &format!("attach-{index:04}"),
            RelationshipAction::Attach,
            child,
            Some("root-id"),
        );
    }

    let (first, counted) = block_on(manager.snapshot_with_counters(&harness.host(), &paging("root-id", 25)));
    let first = first.expect("a page of the tree");
    assert_eq!(first.nodes.len(), 25);
    assert_bounded(counted);
    for (index, node) in first.nodes.iter().enumerate() {
        assert_eq!(node.child_id, session(&children[index]));
    }

    let mut resuming = paging("root-id", 25);
    resuming.cursor = first.next_cursor.clone();
    let (second, page_counted) = block_on(manager.snapshot_with_counters(&harness.host(), &resuming));
    let second = second.expect("a page of the tree");
    assert_bounded(page_counted);
    for (offset, node) in second.nodes.iter().enumerate() {
        assert_eq!(node.child_id, session(&children[25 + offset]));
    }
    assert_eq!(25 + second.nodes.len(), 50);

    let last = children.last().expect("a last child");
    let mut anchoring = paging("root-id", 1);
    anchoring.anchor_id = Some(session(last));
    let (anchored, anchored_counted) = block_on(manager.snapshot_with_counters(&harness.host(), &anchoring));
    let anchored = anchored.expect("a page of the tree");
    assert_eq!(anchored.nodes.len(), 1);
    assert_eq!(anchored.nodes[0].child_id, session(last));
    assert_bounded(anchored_counted);
}

#[test]
fn manager_snapshot_migrates_legacy_control_edges_without_global_discovery() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "legacy-child"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "root-id",
        "legacy-attach",
        RelationshipAction::Attach,
        "legacy-child",
        Some("root-id"),
    );
    env.write_history(
        &harness,
        "legacy-child",
        2,
        vec![turn("index migration candidate", "indexed")],
    );
    env.index_sessions(&harness);
    assert!(
        block_on(
            RelationshipIndex::new(&env.store, &session("root-id"))
                .remove_child(&SubagentId::new("legacy-child").expect("a child id"), &harness.host(),)
        )
        .expect("an index that gave the child up"),
        "the child was indexed, so dropping its slot is what leaves a legacy edge"
    );

    let (snapshot, counted) =
        block_on(manager.snapshot_with_counters(&harness.host(), &TreeQuery::new(session("root-id"))));
    let snapshot = snapshot.expect("a page of the tree");
    assert_eq!(snapshot.nodes.len(), 1);
    assert_eq!(snapshot.nodes[0].child_id, session("legacy-child"));
    assert!(
        counted.discovery_session_ids
            <= MAX_CANDIDATE_READS + RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT * (MAX_SNAPSHOT_MIGRATION_PAGES - 1),
        "a migration walks its own pages rather than the whole index"
    );
}

#[test]
fn manager_snapshot_recovers_every_pending_free_boundary_without_exposing_the_edge() {
    for fail_at in 2..4 {
        let harness = Harness::new();
        let root_id = format!("free-root-{fail_at}");
        let child_id = format!("free-child-{fail_at}");
        let env = Env::holding_with(&harness, &[&root_id, &child_id]);
        let manager = Manager::new(&env.store);
        execute_relationship(
            &harness,
            &manager,
            &root_id,
            &format!("free-attach-{fail_at}"),
            RelationshipAction::Attach,
            &child_id,
            Some(&root_id),
        );
        env.write_control(&child_id, |record| record.parent_id = None);

        env.home.faults().fail_file_sync_at(fail_at);
        let root = session(&root_id);
        assert!(matches!(
            block_on(
                RelationshipIndex::new(&env.store, &root)
                    .remove_child(&SubagentId::new(&child_id).expect("a child id"), &harness.host(),)
            ),
            Err(IndexError::StoreUnavailable)
        ));
        assert!(matches!(
            block_on(RelationshipIndex::new(&env.store, &root).state()),
            Err(IndexError::CommitIndeterminate)
        ));
        let pending = env.read_only();
        assert!(matches!(
            block_on(RelationshipIndex::new(&pending, &root).recover_for_query(&harness.host())),
            Err(IndexError::RecoveryRequired)
        ));

        let restarted = env.reopened();
        let snapshot = block_on(Manager::new(&restarted).snapshot(&harness.host(), &TreeQuery::new(root.clone())))
            .expect("a page of the tree");
        assert!(!snapshot.restart_required);
        assert!(snapshot.nodes.is_empty());

        let recovered = env.read_only();
        assert_eq!(
            block_on(RelationshipIndex::new(&recovered, &root).state())
                .expect("an index that answers again")
                .high_watermark,
            1,
            "the slot the child had stays in the index, freed rather than taken away"
        );
    }
}

#[test]
fn manager_legacy_migration_survives_index_republication_and_restart() {
    let harness = Harness::new();
    let ordinary: Vec<String> = (0..64).map(|index| format!("ordinary-{index:03}")).collect();
    let mut names = vec!["migration-root".to_owned(), "legacy-child".to_owned()];
    names.extend(ordinary.iter().cloned());
    let env = Env::holding_with(&harness, &names.iter().map(String::as_str).collect::<Vec<_>>());
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "migration-root",
        "legacy-attach",
        RelationshipAction::Attach,
        "legacy-child",
        Some("migration-root"),
    );
    for name in std::iter::once(&"legacy-child".to_owned()).chain(ordinary.iter()) {
        env.write_history(&harness, name, 2, vec![turn("index migration candidate", "indexed")]);
    }
    env.index_sessions(&harness);
    assert!(
        block_on(
            RelationshipIndex::new(&env.store, &session("migration-root"))
                .remove_child(&SubagentId::new("legacy-child").expect("a child id"), &harness.host(),)
        )
        .expect("an index that gave the child up")
    );

    let mut discovered = false;
    for turn_index in 0..8 {
        let restarted = env.reopened();
        let snapshot =
            block_on(Manager::new(&restarted).snapshot(&harness.host(), &TreeQuery::new(session("migration-root"))))
                .expect("a page of the tree");
        if snapshot.nodes.len() == 1 {
            discovered = snapshot.nodes[0].child_id == session("legacy-child");
        }
        if discovered {
            break;
        }
        env.write_history(
            &harness,
            "migration-root",
            100 + turn_index,
            vec![turn("index migration candidate", "indexed")],
        );
        env.index_sessions(&harness);
    }
    assert!(
        discovered,
        "a migration that keeps losing its snapshot still gets through the index"
    );
}

#[test]
fn malformed_relationship_header_degrades_without_erasing_recovery_evidence() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["repair-root", "repair-child"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "repair-root",
        "repair-attach",
        RelationshipAction::Attach,
        "repair-child",
        Some("repair-root"),
    );
    env.write_history(
        &harness,
        "repair-child",
        2,
        vec![turn("index migration candidate", "indexed")],
    );
    env.index_sessions(&harness);

    let original = env.read_managed_up_to("repair-root", SUBAGENT_RELATIONSHIP_INDEX_FILE, 1024);
    env.write_managed("repair-root", SUBAGENT_RELATIONSHIP_INDEX_FILE, MALFORMED);

    for _ in 0..2 {
        let refused = block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("repair-root"))))
            .expect_err("an index that is not one answers nothing");
        assert_eq!(refused.code, FailureCode::StoreFailure);
    }
    assert_eq!(
        env.read_managed_up_to("repair-root", SUBAGENT_RELATIONSHIP_INDEX_FILE, 1024),
        MALFORMED,
        "what is wrong with the index is left where somebody can look at it"
    );

    env.write_managed("repair-root", SUBAGENT_RELATIONSHIP_INDEX_FILE, &original);
    let restored = block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("repair-root"))))
        .expect("a page of the tree");
    assert_eq!(restored.nodes.len(), 1);
    assert_eq!(restored.nodes[0].child_id, session("repair-child"));
}

#[test]
fn malformed_relationship_page_recovers_through_bounded_canonical_migration() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["repair-root", "repair-child"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "repair-root",
        "repair-attach",
        RelationshipAction::Attach,
        "repair-child",
        Some("repair-root"),
    );
    env.write_history(
        &harness,
        "repair-child",
        2,
        vec![turn("index migration candidate", "indexed")],
    );
    env.index_sessions(&harness);
    env.write_managed("repair-root", &page_file_name(0), MALFORMED);

    let mut recovered = false;
    for _ in 0..4 {
        let snapshot = block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("repair-root"))));
        if let Ok(snapshot) = snapshot
            && snapshot.nodes.len() == 1
        {
            recovered = snapshot.nodes[0].child_id == session("repair-child");
        }
        if recovered {
            break;
        }
    }
    assert!(
        recovered,
        "a page that is not one is rebuilt from what the children themselves say"
    );
}

#[test]
fn manager_snapshot_revalidates_stale_edges_and_diagnoses_relevant_corrupt_records() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-id"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "root-id",
        "attach-child",
        RelationshipAction::Attach,
        "child-id",
        Some("root-id"),
    );
    env.write_control("child-id", |record| {
        record.parent_id = Some(session("missing-root"));
    });

    let stale =
        block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("root-id")))).expect("a page of the tree");
    assert!(
        stale.nodes.is_empty(),
        "an indexed edge the child itself does not claim is not a child"
    );

    env.write_managed("child-id", CONTROL_RECORD_FILE, HALF_A_RECORD);
    let corrupt =
        block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("root-id")))).expect("a page of the tree");
    assert!(corrupt.nodes.is_empty());
    assert_eq!(corrupt.diagnostics.len(), 1);
    assert_eq!(corrupt.diagnostics[0].session_id, session("child-id"));
    assert_eq!(corrupt.diagnostics[0].code, TreeDiagnosticCode::ControlRecordInvalid);
}

#[test]
fn unrelated_corrupt_control_metadata_does_not_poison_a_healthy_root_snapshot() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["healthy-root", "healthy-child", "corrupt-chat"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "healthy-root",
        "attach-healthy-child",
        RelationshipAction::Attach,
        "healthy-child",
        Some("healthy-root"),
    );
    env.write_managed("corrupt-chat", CONTROL_RECORD_FILE, HALF_A_RECORD);

    let snapshot = block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("healthy-root"))))
        .expect("a page of the tree");
    assert_eq!(snapshot.nodes.len(), 1);
    assert_eq!(snapshot.nodes[0].child_id, session("healthy-child"));
    assert!(snapshot.diagnostics.is_empty());
    assert!(!snapshot.diagnostics_truncated);

    assert!(
        block_on(trogonai_harness_session::listing::subagent_control_candidates(
            &env.store,
            &harness.host()
        ))
        .contains(&session("corrupt-chat")),
        "a chat whose control record is wrong is still a chat"
    );
    drop(
        block_on(
            env.store
                .root()
                .resume_for_write(&session("corrupt-chat"), &Options::default(), &harness.host()),
        )
        .expect("a chat that still opens"),
    );
}

#[test]
fn unrelated_canonical_cycle_is_isolated_from_a_healthy_root_snapshot() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["healthy-root", "healthy-child", "cycle-a", "cycle-b"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "healthy-root",
        "attach-healthy-child",
        RelationshipAction::Attach,
        "healthy-child",
        Some("healthy-root"),
    );
    write_canonical_parent(&harness, &env, "cycle-a", "cycle-b");
    write_canonical_parent(&harness, &env, "cycle-b", "cycle-a");

    let healthy = block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("healthy-root"))))
        .expect("a page of the tree");
    assert_eq!(healthy.nodes.len(), 1);
    assert_eq!(healthy.nodes[0].child_id, session("healthy-child"));
    assert!(healthy.diagnostics.is_empty());
    assert!(!healthy.diagnostics_truncated);

    let cyclic = block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("cycle-a"))))
        .expect_err("a tree that is its own ancestor is not a tree");
    assert_eq!(cyclic.code, FailureCode::RelationshipCycle);

    let candidates = block_on(trogonai_harness_session::listing::subagent_control_candidates(
        &env.store,
        &harness.host(),
    ));
    assert!(candidates.contains(&session("cycle-a")));
    assert!(candidates.contains(&session("cycle-b")));
    for id in ["cycle-a", "cycle-b"] {
        drop(
            block_on(
                env.store
                    .root()
                    .resume_for_write(&session(id), &Options::default(), &harness.host()),
            )
            .expect("a chat that still opens"),
        );
    }
}

#[test]
fn unrelated_over_depth_component_is_isolated_from_a_healthy_root_snapshot() {
    const TEST_DEPTH: usize = 8;
    let harness = Harness::new();
    let deep: Vec<String> = (0..TEST_DEPTH).map(|index| format!("deep-{index:04}")).collect();
    let mut names = vec![
        "healthy-root".to_owned(),
        "healthy-child".to_owned(),
        "deep-root".to_owned(),
    ];
    names.extend(deep.iter().cloned());
    let env = Env::holding_with(&harness, &names.iter().map(String::as_str).collect::<Vec<_>>());
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "healthy-root",
        "attach-healthy-child",
        RelationshipAction::Attach,
        "healthy-child",
        Some("healthy-root"),
    );
    for (index, child) in deep.iter().enumerate() {
        let parent = if index == 0 { "deep-root" } else { &deep[index - 1] };
        write_canonical_parent(&harness, &env, child, parent);
    }
    let depth = DepthLimit::new(TEST_DEPTH).expect("a depth a walk could be held to");

    let (healthy, _) =
        block_on(manager.snapshot_with_depth_limit(&harness.host(), &TreeQuery::new(session("healthy-root")), depth));
    let healthy = healthy.expect("a page of the tree");
    assert_eq!(healthy.nodes.len(), 1);
    assert_eq!(healthy.nodes[0].child_id, session("healthy-child"));
    assert!(healthy.diagnostics.is_empty());
    assert!(!healthy.diagnostics_truncated);

    let mut query = TreeQuery::new(session("deep-root"));
    loop {
        let (page, _) = block_on(manager.snapshot_with_depth_limit(&harness.host(), &query, depth));
        match page {
            Err(failure) => {
                assert_eq!(failure.code, FailureCode::GraphTooDeep);
                break;
            }
            Ok(page) => {
                query.cursor = Some(page.next_cursor.expect("a walk that has not finished has a cursor"));
            }
        }
    }

    let candidates = block_on(trogonai_harness_session::listing::subagent_control_candidates(
        &env.store,
        &harness.host(),
    ));
    assert!(candidates.contains(&session("deep-0000")));
    assert!(candidates.contains(&session("deep-0007")));
    drop(
        block_on(
            env.store
                .root()
                .resume_for_write(&session("deep-0007"), &Options::default(), &harness.host()),
        )
        .expect("a chat that still opens"),
    );
}

#[test]
fn relationship_recovery_and_candidate_snapshot_remain_retryable_across_commit_failures() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["retry-root", "retry-child"]);
    let manager = Manager::new(&env.store);
    execute_relationship(
        &harness,
        &manager,
        "retry-root",
        "retry-attach",
        RelationshipAction::Attach,
        "retry-child",
        Some("retry-root"),
    );
    env.write_history(
        &harness,
        "retry-child",
        2,
        vec![turn("index migration candidate", "indexed")],
    );
    env.index_sessions(&harness);
    let root = session("retry-root");
    let child = SubagentId::new("retry-child").expect("a child id");
    let index = RelationshipIndex::new(&env.store, &root);
    assert!(block_on(index.remove_child(&child, &harness.host())).expect("a freed slot"));

    env.home.faults().fail_file_sync_at(2);
    assert!(matches!(
        block_on(index.ensure_child(&child, &harness.host())),
        Err(IndexError::StoreUnavailable)
    ));
    block_on(index.recover_for_query(&harness.host())).expect("an index put back together");

    assert!(block_on(index.remove_child(&child, &harness.host())).expect("a freed slot"));
    env.home.faults().fail_file_sync_at(2);
    assert!(matches!(
        block_on(index.ensure_child(&child, &harness.host())),
        Err(IndexError::StoreUnavailable)
    ));
    env.home.faults().fail_dir_sync_at(1);
    assert!(matches!(
        block_on(index.recover_for_query(&harness.host())),
        Err(IndexError::CommitIndeterminate)
    ));
    block_on(index.recover_for_query(&harness.host())).expect("a recovery that finishes when the store answers again");

    assert!(
        !block_on(trogonai_harness_session::listing::relationship_migration_candidates(
            &env.store,
            MigrationCursor::default(),
            &harness.host(),
        ))
        .expect("a page of candidates")
        .ids
        .is_empty(),
        "the candidate snapshot is still walkable after every one of those"
    );
}

#[test]
fn writable_migration_query_repairs_malformed_candidate_input_for_later_read_only_use() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["candidate-session"]);
    env.write_history(
        &harness,
        "candidate-session",
        2,
        vec![turn("index migration candidate", "indexed")],
    );
    env.index_sessions(&harness);
    block_on(trogonai_harness_session::listing::relationship_migration_candidates(
        &env.store,
        MigrationCursor::default(),
        &harness.host(),
    ))
    .expect("a snapshot taken by a store that may write");

    let sessions = env.store.root().sessions().expect("a sessions directory");
    block_on(sessions.replace(
        &LeafName::new(MIGRATION_SNAPSHOT_FILE).expect("a name trogonai chose itself"),
        MALFORMED,
    ))
    .expect("bytes that land");

    let read_only = env.read_only();
    assert!(
        block_on(trogonai_harness_session::listing::relationship_migration_candidates(
            &read_only,
            MigrationCursor::default(),
            &harness.host(),
        ))
        .is_err(),
        "a store that may not write cannot replace a snapshot that is not one"
    );

    let repaired = block_on(trogonai_harness_session::listing::relationship_migration_candidates(
        &env.store,
        MigrationCursor::default(),
        &harness.host(),
    ))
    .expect("a snapshot taken again");
    assert_eq!(repaired.ids, vec![session("candidate-session")]);
    assert_eq!(
        block_on(trogonai_harness_session::listing::relationship_migration_candidates(
            &read_only,
            MigrationCursor::default(),
            &harness.host(),
        ))
        .expect("a snapshot somebody else repaired")
        .ids
        .len(),
        1
    );
}

#[test]
fn manager_configure_and_lifecycle_changes_are_durable() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-id", "create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("child", None), &creating)).expect("a child that was started");

    let configured = receipt(
        block_on(manager.execute(
            &harness.host(),
            &configure("child-id"),
            &context("parent-id", "configure", 2),
        ))
        .expect("a child that was set up differently"),
    );
    assert_eq!(configured.code, OutcomeCode::Configured);

    block_on(manager.execute(
        &harness.host(),
        &lifecycle("child-id", LifecycleAction::Close),
        &context("parent-id", "close", 3),
    ))
    .expect("a child that was archived");
    block_on(manager.execute(
        &harness.host(),
        &lifecycle("child-id", LifecycleAction::Reopen),
        &context("parent-id", "reopen", 4),
    ))
    .expect("a child that came back out of the archive");

    let read = inspection(
        block_on(manager.execute(
            &harness.host(),
            &inspect_sections("child-id", 20, &[InspectSection::Status, InspectSection::Configuration]),
            &Context::new(session("parent-id"), UnixMillis::new(5)),
        ))
        .expect("a reading of the child"),
    );
    assert_eq!(read.status, Some(State::Idle));
    let settings = read.configuration.expect("the configuration that was asked for");
    assert_eq!(settings.name.as_str(), "renamed");
    assert_eq!(
        settings.model,
        Some(ModelId::new("test/other-model").expect("a model id"))
    );
    assert_eq!(settings.permission_mode, PermissionMode::Ask);
}

#[test]
fn manager_operations_are_idempotent_and_conflicting_operation_reuse_fails() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "other-parent", "child-id", "attach-child"]);
    let manager = Manager::new(&env.store);
    let starting = create("child", None);

    let mut first_context = context("parent-id", "same-op", 1);
    first_context.created_child_id = Some(session("child-id"));
    let first = receipt(
        block_on(manager.execute(&harness.host(), &starting, &first_context)).expect("a child that was started"),
    );

    let mut replaying = context("parent-id", "same-op", 2);
    replaying.created_child_id = Some(session("child-id"));
    replaying.expected_generation = Some(0);
    let replay = receipt(
        block_on(manager.execute(&harness.host(), &starting, &replaying))
            .expect("the receipt the first call left behind"),
    );
    assert_eq!(first.generation, replay.generation);

    let mut elsewhere = context("other-parent", "same-op", 2);
    elsewhere.created_child_id = Some(session("child-id"));
    assert_eq!(
        block_on(manager.execute(&harness.host(), &starting, &elsewhere))
            .expect_err("one name belongs to the caller that used it")
            .code,
        FailureCode::OperationConflict
    );

    let saying = send("child-id", "different");
    assert_eq!(
        block_on(manager.execute(&harness.host(), &saying, &context("parent-id", "same-op", 3),))
            .expect_err("one name cannot stand for two different calls")
            .code,
        FailureCode::OperationConflict
    );

    let mut stale = context("parent-id", "new-operation", 4);
    stale.expected_generation = Some(0);
    assert_eq!(
        block_on(manager.execute(&harness.host(), &saying, &stale))
            .expect_err("the record moved since the caller read it")
            .code,
        FailureCode::StaleGeneration
    );

    let same_content = send("child-id", "same content");
    block_on(manager.execute(
        &harness.host(),
        &same_content,
        &context("parent-id", "source-operation", 5),
    ))
    .expect("a turn that was queued");
    assert_eq!(
        block_on(manager.execute(
            &harness.host(),
            &same_content,
            &context("other-parent", "source-operation", 6),
        ))
        .expect_err("the same words from a different caller are a different call")
        .code,
        FailureCode::OperationConflict
    );

    let attach = relationship_command(RelationshipAction::Attach, "attach-child", None);
    let mut attaching = context("parent-id", "effective-parent-operation", 7);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    block_on(manager.execute(&harness.host(), &attach, &attaching)).expect("a child that moved");
    let mut competing = context("other-parent", "effective-parent-operation", 8);
    competing.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(&harness.host(), &attach, &competing))
            .expect_err("the parent a call lands on is part of what the call is")
            .code,
        FailureCode::OperationConflict
    );
}

#[derive(Debug, Default)]
struct PublishCapture {
    seen: Mutex<(usize, u64)>,
}

impl PublishCapture {
    fn calls(&self) -> usize {
        self.seen.lock().expect("no test panics while holding this").0
    }

    fn generation(&self) -> u64 {
        self.seen.lock().expect("no test panics while holding this").1
    }

    fn forget(&self) {
        self.seen.lock().expect("no test panics while holding this").0 = 0;
    }
}

impl Publisher for PublishCapture {
    fn publish(&self, record: &control_store::Record) {
        let mut seen = self.seen.lock().expect("no test panics while holding this");
        seen.0 += 1;
        seen.1 = record.generation;
    }
}

#[test]
fn bounded_replay_identity_classifies_retained_expired_and_new_without_effects() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let capture = PublishCapture::default();
    let manager = Manager::with_options(
        &env.store,
        trogonai_harness_subagent::manager::Options {
            publisher: Some(&capture),
        },
    );
    let starting = create("child", None);
    let create_id = bound("create-call", 4);
    let creating = admitted_context("parent-id", &create_id, 4, 1, Some("child-id"));

    let first =
        receipt(block_on(manager.execute(&harness.host(), &starting, &creating)).expect("a child that was started"));
    let replay = receipt(
        block_on(manager.execute(&harness.host(), &starting, &creating))
            .expect("the receipt the first call left behind"),
    );
    assert_eq!(first.generation, replay.generation);
    assert_eq!(capture.calls(), 1, "a replay commits nothing to publish");

    env.write_control("child-id", |record| {
        record.operations.clear();
        record.events.clear();
        record.events_evicted_through = record.next_event_sequence - 1;
        record.notification_cursor = record.events_evicted_through;
        record.model_replay_floor = 5;
    });

    capture.forget();
    let mut unadmitted = creating.clone();
    unadmitted.operation_identity = Some(AdmittedIdentity {
        identity: ReceiptIdentity {
            source: OperationIdentitySource::Model,
            epoch: 4,
        },
        admitted: false,
    });
    assert_eq!(
        block_on(manager.execute(&harness.host(), &starting, &unadmitted))
            .expect_err("a replay under a closed window has no answer left")
            .code,
        FailureCode::OperationReplayExpired
    );
    assert_eq!(capture.calls(), 0, "a refusal changes nothing");
    let observed = env.control("child-id");
    assert_eq!(observed.generation, 1);
    assert!(observed.operations.is_empty());

    let renaming = configure_named("child-id", "new generation");
    let configure_id = bound("configure-call", 5);
    let accepted = receipt(
        block_on(manager.execute(
            &harness.host(),
            &renaming,
            &admitted_context("parent-id", &configure_id, 5, 2, None),
        ))
        .expect("a child that was set up differently"),
    );
    assert_eq!(accepted.code, OutcomeCode::Configured);
    assert_eq!(capture.calls(), 1);
}

#[test]
fn canonical_byte_compaction_preserves_active_work_and_continued_control_operations() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let create_id = bound("byte-create", 0);
    block_on(manager.execute(
        &harness.host(),
        &create("byte-window-child", None),
        &admitted_context("parent-id", &create_id, 0, 1, Some("child-id")),
    ))
    .expect("a child that was started");

    let content = "x".repeat(MAX_MESSAGE_BYTES);
    for epoch in 1..10u64 {
        let operation_id = bound(&format!("byte-send-{epoch}"), epoch);
        let at = i64::try_from(epoch * 3).expect("a moment that fits");
        receipt(
            block_on(manager.execute(
                &harness.host(),
                &send("child-id", &content),
                &admitted_context("parent-id", &operation_id, epoch, at, None),
            ))
            .expect("a turn that was queued"),
        );
        env.write_control("child-id", |record| {
            let index = record.queue.len() - 1;
            assert_eq!(record.queue[index].status, QueueStatus::Pending);
            let work_id = record.queue[index].id.clone();
            record.queue[index].status = QueueStatus::Running;
            record.state = State::Running;
            append_revision(
                record,
                &[TransitionInput {
                    work_item_id: work_id.clone(),
                    previous: Some(QueueStatus::Pending),
                    current: QueueStatus::Running,
                    reason: None,
                }],
                UnixMillis::new(at + 1),
            )
            .expect("a revision that fits");
            record.queue[index].status = QueueStatus::Completed;
            record.state = State::Idle;
            append_revision(
                record,
                &[TransitionInput {
                    work_item_id: work_id,
                    previous: Some(QueueStatus::Running),
                    current: QueueStatus::Completed,
                    reason: None,
                }],
                UnixMillis::new(at + 2),
            )
            .expect("a revision that fits");
        });
    }
    assert!(
        env.control("child-id").queue_evicted,
        "nine of those do not fit in what a record will hold"
    );

    let final_id = bound("active-send", 10);
    receipt(
        block_on(manager.execute(
            &harness.host(),
            &send("child-id", &content),
            &admitted_context("parent-id", &final_id, 10, 200, None),
        ))
        .expect("a turn that was queued"),
    );
    let active = env.control("child-id");
    let retained = active.queue.last().expect("the turn that has not been picked up");
    assert_eq!(retained.status, QueueStatus::Pending);
    assert_eq!(retained.content, content, "what is still to do is kept whole");

    let read = inspection(
        block_on(manager.execute(
            &harness.host(),
            &inspect_sections("child-id", 20, &[InspectSection::Messages, InspectSection::Events]),
            &Context::new(session("parent-id"), UnixMillis::new(201)),
        ))
        .expect("a reading of the child"),
    );
    assert!(read.restart_required, "a reader is told what it can no longer be shown");

    let cancel_id = bound("byte-cancel", 11);
    let cancelling = admitted_context("parent-id", &cancel_id, 11, 203, None);
    let cancel = lifecycle("child-id", LifecycleAction::Cancel);
    let cancelled =
        receipt(block_on(manager.execute(&harness.host(), &cancel, &cancelling)).expect("a child that was stopped"));
    let replay = receipt(
        block_on(manager.execute(&harness.host(), &cancel, &cancelling))
            .expect("the receipt the first call left behind"),
    );
    assert_eq!(
        cancelled.generation, replay.generation,
        "a compaction that keeps the active work keeps its operation too"
    );
    assert_eq!(env.control("child-id").state, State::Idle);
}

#[test]
fn committed_relationship_replay_precedes_later_graph_preconditions() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-actor", "child-a", "child-b", "other-parent"]);
    let manager = Manager::new(&env.store);
    let original_command = relationship_command(RelationshipAction::Attach, "child-a", Some("child-b"));

    let mut attaching = context("root-actor", "original-attach", 1);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    let original =
        receipt(block_on(manager.execute(&harness.host(), &original_command, &attaching)).expect("a child that moved"));
    assert_eq!(original.code, OutcomeCode::RelationshipChanged);

    execute_relationship(
        &harness,
        &manager,
        "root-actor",
        "detach-child-a",
        RelationshipAction::Detach,
        "child-a",
        None,
    );
    execute_relationship(
        &harness,
        &manager,
        "root-actor",
        "attach-child-b-to-a",
        RelationshipAction::Attach,
        "child-b",
        Some("child-a"),
    );
    assert!(slot(&env, "child-b", "child-a").is_none());
    assert!(slot(&env, "child-a", "child-b").is_some());

    let mut replaying = context("root-actor", "original-attach", 9);
    replaying.relationship_authorization = RelationshipAuthorization::Direct;
    let replay = receipt(
        block_on(manager.execute(&harness.host(), &original_command, &replaying))
            .expect("the receipt the first call left behind"),
    );
    assert_eq!(replay.code, OutcomeCode::RelationshipChanged);
    assert_eq!(original.generation, replay.generation);
    assert_eq!(original.event_sequence, replay.event_sequence);
    assert_eq!(original.request_fingerprint, replay.request_fingerprint);
    assert_eq!(original.fingerprint, replay.fingerprint);
    assert!(
        slot(&env, "child-b", "child-a").is_none(),
        "a replay hands back what was decided, it does not decide again"
    );
    assert!(slot(&env, "child-a", "child-b").is_some());
    let resumable = env.resumable(&harness);
    assert!(resumable.iter().any(|id| id == &session("child-a")));
    assert!(!resumable.iter().any(|id| id == &session("child-b")));

    let mut different_actor = context("different-actor", "original-attach", 10);
    different_actor.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(&harness.host(), &original_command, &different_actor))
            .expect_err("one name belongs to the caller that used it")
            .code,
        FailureCode::OperationConflict
    );

    let elsewhere = relationship_command(RelationshipAction::Attach, "child-a", Some("other-parent"));
    let mut changed_parent = context("root-actor", "original-attach", 11);
    changed_parent.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(&harness.host(), &elsewhere, &changed_parent))
            .expect_err("the parent a call lands on is part of what the call is")
            .code,
        FailureCode::OperationConflict
    );

    let other_action = relationship_command(RelationshipAction::Reparent, "child-a", Some("child-b"));
    let mut changed_command = context("root-actor", "original-attach", 12);
    changed_command.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(&harness.host(), &other_action, &changed_command))
            .expect_err("one name cannot stand for two different calls")
            .code,
        FailureCode::OperationConflict
    );
}

#[test]
fn prepublished_relationship_rollback_invalidates_the_resume_projection() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["rollback-parent", "rollback-child"]);
    let manager = Manager::new(&env.store);

    block_on(
        RelationshipIndex::new(&env.store, &session("rollback-parent"))
            .ensure_child(&SubagentId::new("rollback-child").expect("a child id"), &harness.host()),
    )
    .expect("a child the index knows about");
    block_on(trogonai_harness_session::listing::invalidate_index(
        &env.store,
        &harness.host(),
    ))
    .expect("an index set aside");
    assert!(
        env.resumable(&harness)
            .iter()
            .any(|id| id == &session("rollback-parent")),
        "the projection shows a parent the control record never agreed to"
    );

    let mut capability = block_on(env.store.open_subagent_control_writable(&session("rollback-child")))
        .expect("a writable hold on the subagent branch");
    let mut store = control_store::Store::new(&mut capability, session("rollback-child"));
    block_on(manager.rollback_prepublished_relationship_if_uncommitted(
        &harness.host(),
        &mut store,
        &session("rollback-parent"),
        &session("rollback-child"),
    ))
    .expect("a projection put back the way the record says");
    drop(capability);

    assert!(
        !env.resumable(&harness)
            .iter()
            .any(|id| id == &session("rollback-parent")),
        "what the rollback unpublished is not listed again"
    );
}

#[test]
fn committed_attach_replay_ignores_later_bootstrap_preference_changes() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let command = relationship_command(RelationshipAction::Attach, "child-id", Some("parent-id"));

    let mut attaching = context("parent-id", "stable-bootstrap-attach", 1);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    let original =
        receipt(block_on(manager.execute(&harness.host(), &command, &attaching)).expect("a child that moved"));

    let mut writable = block_on(env.store.root().resume_for_write(
        &session("child-id"),
        &Options::default(),
        &harness.host(),
    ))
    .expect("a session taken up for writing");
    block_on(writable.append_event(
        Event::PreferencesChanged(PreferencesChanged {
            provider: None,
            service_tier: None,
            model: Some(ModelId::new("changed/model").expect("a model id")),
            effort: Some(ReasoningEffort::Named(
                EffortName::new("low").expect("an effort a provider named"),
            )),
            fast_mode: None,
        }),
        UnixMillis::new(2),
        FailedTailDisposition::RetryExpectedTail,
        &Options::default(),
        &harness.host(),
    ))
    .expect("a preference that landed");
    drop(writable);

    let mut replaying = context("parent-id", "stable-bootstrap-attach", 3);
    replaying.relationship_authorization = RelationshipAuthorization::Direct;
    let replay = receipt(
        block_on(manager.execute(&harness.host(), &command, &replaying))
            .expect("the receipt the first call left behind"),
    );
    assert_eq!(replay.code, OutcomeCode::RelationshipChanged);
    assert_eq!(original.generation, replay.generation);
    assert_eq!(
        original.fingerprint, replay.fingerprint,
        "what was bootstrapped then is what the receipt still says"
    );
}

#[test]
fn manager_pagination_returns_restart_on_stale_cursor() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let mut creating = context("parent-id", "create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("child", None), &creating)).expect("a child that was started");

    let stale = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some("child-id".to_owned()),
            sections: vec![InspectSection::Events],
            cursor: Some(
                Cursor {
                    generation: 0,
                    offset: 0,
                }
                .to_string(),
            ),
            limit: Some(1),
            wait: None,
        }),
        ..CommandInput::default()
    })
    .expect("an inspect command");
    let read = inspection(
        block_on(manager.execute(
            &harness.host(),
            &stale,
            &Context::new(session("parent-id"), UnixMillis::new(2)),
        ))
        .expect("a reading of the child"),
    );
    assert!(
        read.restart_required,
        "a cursor into a run that is gone asks the reader to start over"
    );
}

#[test]
fn resume_projection_follows_current_occupied_relationships_after_detach_and_reparent() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-a", "root-b", "child-a", "child-b"]);
    let manager = Manager::new(&env.store);

    let mut creating_a = context("root-a", "resume-create-a", 1);
    creating_a.created_child_id = Some(session("child-a"));
    receipt(
        block_on(manager.execute(&harness.host(), &create("child-a", None), &creating_a))
            .expect("a child that was started"),
    );
    let mut creating_b = context("root-a", "resume-create-b", 2);
    creating_b.created_child_id = Some(session("child-b"));
    receipt(
        block_on(manager.execute(&harness.host(), &create("child-b", None), &creating_b))
            .expect("a child that was started"),
    );

    let both = env.resumable(&harness);
    assert!(both.iter().any(|id| id == &session("root-a")));
    assert!(!both.iter().any(|id| id == &session("root-b")));

    receipt(
        block_on(manager.execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Detach, "child-a", None),
            &context("root-a", "resume-detach-a", 3),
        ))
        .expect("a child that moved"),
    );
    assert!(
        env.resumable(&harness).iter().any(|id| id == &session("root-a")),
        "one child left under it is enough to keep it listed"
    );

    let mut moving = context("root-a", "resume-reparent-b", 4);
    moving.relationship_authorization = RelationshipAuthorization::Direct;
    receipt(
        block_on(manager.execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Reparent, "child-b", Some("root-b")),
            &moving,
        ))
        .expect("a child that moved"),
    );

    let moved = env.resumable(&harness);
    assert!(!moved.iter().any(|id| id == &session("root-a")));
    assert!(moved.iter().any(|id| id == &session("root-b")));

    let restarted = block_on(trogonai_harness_session::listing::list_resumable_page(
        &env.read_only(),
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page of what could be resumed");
    let after_restart: Vec<SessionId> = restarted.summaries.into_iter().map(|summary| summary.id).collect();
    assert!(!after_restart.iter().any(|id| id == &session("root-a")));
    assert!(after_restart.iter().any(|id| id == &session("root-b")));
}

#[test]
fn exact_relationship_replay_repairs_a_failed_resume_index_marker() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["marker-parent", "marker-parent-b", "marker-child"]);
    env.resumable(&harness);
    env.block_index_marker();

    let manager = Manager::new(&env.store);
    let starting = create("marker-child", None);
    let mut creating = context("marker-parent", "marker-create", 1);
    creating.created_child_id = Some(session("marker-child"));
    assert_eq!(
        block_on(manager.execute(&harness.host(), &starting, &creating))
            .expect_err("the projection could not be told what the record already says")
            .code,
        FailureCode::ControlCommitIndeterminate
    );

    let committed = env.control("marker-child");
    assert_eq!(committed.operations.len(), 1);
    assert_eq!(committed.parent_id, Some(session("marker-parent")));

    env.unblock_index_marker();
    let replayed = receipt(
        block_on(manager.execute(&harness.host(), &starting, &creating))
            .expect("the receipt the first call left behind"),
    );
    assert_eq!(replayed.code, OutcomeCode::Created);
    assert_eq!(replayed.id.as_str(), "marker-create");
    assert!(
        env.resumable(&harness).iter().any(|id| id == &session("marker-parent")),
        "the replay is what finally publishes what committed"
    );
    assert_eq!(env.control("marker-child").operations.len(), 1);

    env.block_index_marker();
    let detach = relationship_command(RelationshipAction::Detach, "marker-child", None);
    let detaching = context("marker-parent", "marker-detach", 2);
    assert_eq!(
        block_on(manager.execute(&harness.host(), &detach, &detaching))
            .expect_err("the projection could not be told what the record already says")
            .code,
        FailureCode::ControlCommitIndeterminate
    );
    env.unblock_index_marker();
    assert_eq!(
        receipt(
            block_on(manager.execute(&harness.host(), &detach, &detaching))
                .expect("the receipt the first call left behind"),
        )
        .code,
        OutcomeCode::RelationshipChanged
    );
    assert!(!env.resumable(&harness).iter().any(|id| id == &session("marker-parent")));

    let mut attaching = context("marker-parent-b", "marker-attach", 3);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    receipt(
        block_on(manager.execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Attach, "marker-child", Some("marker-parent-b")),
            &attaching,
        ))
        .expect("a child that moved"),
    );
    env.resumable(&harness);

    env.block_index_marker();
    let reparent = relationship_command(RelationshipAction::Reparent, "marker-child", Some("marker-parent"));
    let mut moving = context("marker-parent-b", "marker-reparent", 4);
    moving.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(&harness.host(), &reparent, &moving))
            .expect_err("the projection could not be told what the record already says")
            .code,
        FailureCode::ControlCommitIndeterminate
    );
    env.unblock_index_marker();
    assert_eq!(
        receipt(
            block_on(manager.execute(&harness.host(), &reparent, &moving))
                .expect("the receipt the first call left behind"),
        )
        .code,
        OutcomeCode::RelationshipChanged
    );

    let after = env.resumable(&harness);
    assert!(after.iter().any(|id| id == &session("marker-parent")));
    assert!(!after.iter().any(|id| id == &session("marker-parent-b")));
    assert_eq!(env.control("marker-child").operations.len(), 4);
}

/// There is no process to spawn here, so the second owner is a second store over the same home
/// holding the session open for writing, which takes the same lock through the same path and is
/// refused to anybody else the same way.
#[test]
fn control_queue_admission_remains_available_while_another_owner_holds_the_session_lock() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let mut creating = context("parent-id", "create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("child", None), &creating)).expect("a child that was started");

    let owner = env.reopened();
    let held = block_on(
        owner
            .root()
            .resume_for_write(&session("child-id"), &Options::default(), &harness.host()),
    )
    .expect("a session taken up for writing");
    assert!(
        block_on(
            env.store
                .root()
                .resume_for_write(&session("child-id"), &Options::default(), &harness.host(),)
        )
        .is_err(),
        "the transcript lock is somebody else's while that owner holds it"
    );

    let queued = receipt(
        block_on(manager.execute(
            &harness.host(),
            &send("child-id", "queued under transcript owner"),
            &context("parent-id", "send", 2),
        ))
        .expect("a turn that was queued"),
    );
    assert_eq!(
        queued.code,
        OutcomeCode::MessageQueued,
        "the control record is a different lock from the transcript"
    );
    drop(held);
}

#[test]
fn indeterminate_control_replacement_is_reconciled_before_publication() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let capture = PublishCapture::default();
    let manager = Manager::with_options(
        &env.store,
        trogonai_harness_subagent::manager::Options {
            publisher: Some(&capture),
        },
    );
    let mut creating = context("parent-id", "create", 1);
    creating.created_child_id = Some(session("child-id"));

    env.home.faults().fail_dir_sync_at(CONTROL_RECORD_SYNC);
    let created = receipt(
        block_on(manager.execute(&harness.host(), &create("child", None), &creating))
            .expect("a child that was started"),
    );

    assert_eq!(created.code, OutcomeCode::Created);
    assert!(
        env.home.faults().dir_syncs() > CONTROL_RECORD_SYNC,
        "the sync that could not be told apart from a crash is gone back to"
    );
    assert_eq!(capture.calls(), 1, "what committed is published once");
    assert_eq!(capture.generation(), created.generation);
    assert_eq!(
        env.control("child-id").generation,
        created.generation,
        "one record, at the generation that was published"
    );
}

#[test]
fn indeterminate_relationship_projection_never_exposes_a_half_committed_edge() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let mut attaching = context("root-id", "half-edge", 1);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;

    env.home.faults().fail_dir_sync_at(RELATIONSHIP_PREPUBLISH_SYNC);
    assert_eq!(
        block_on(manager.execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Attach, "child-id", Some("root-id")),
            &attaching,
        ))
        .expect_err("the edge landed or did not, and which cannot be told")
        .code,
        FailureCode::ControlCommitIndeterminate
    );
    env.home.faults().heal();

    block_on(
        RelationshipIndex::new(&env.store, &session("root-id"))
            .ensure_child(&SubagentId::new("child-id").expect("a child id"), &harness.host()),
    )
    .expect("a child the index knows about");
    let snapshot =
        block_on(manager.snapshot(&harness.host(), &TreeQuery::new(session("root-id")))).expect("a page of the tree");
    assert!(
        snapshot.nodes.is_empty(),
        "an edge only the projection knows about is not an edge"
    );
}

#[test]
fn failed_canonical_rollback_observation_retains_the_prepublished_relationship() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-id"]);
    let manager = Manager::new(&env.store);
    block_on(
        RelationshipIndex::new(&env.store, &session("root-id"))
            .ensure_child(&SubagentId::new("child-id").expect("a child id"), &harness.host()),
    )
    .expect("a child the index knows about");
    env.write_managed("child-id", CONTROL_RECORD_FILE, HALF_A_RECORD);

    let mut capability = block_on(env.store.open_subagent_control_writable(&session("child-id")))
        .expect("a writable hold on the subagent branch");
    let mut store = control_store::Store::new(&mut capability, session("child-id"));
    assert_eq!(
        block_on(manager.rollback_prepublished_relationship_if_uncommitted(
            &harness.host(),
            &mut store,
            &session("root-id"),
            &session("child-id"),
        ))
        .expect_err("what the record says cannot be read, so nothing may be undone")
        .code,
        FailureCode::ControlCommitIndeterminate
    );
    drop(capability);

    let page = block_on(RelationshipIndex::new(&env.store, &session("root-id")).page(
        None,
        trogonai_harness_subagent::PageLimit::new(1).expect("a page size"),
        trogonai_harness_subagent::relationship_index::ScanLimit::new(1).expect("a scan budget"),
    ))
    .expect("a page of candidates");
    assert_eq!(page.candidates.len(), 1);
    assert_eq!(page.candidates[0].child_id.as_str(), "child-id");
}

#[test]
fn message_admission_rejects_corrupt_communication_before_control_mutation() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);

    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", None), &creating)).expect("a child that was started");

    let first_send = send("child-id", "first message");
    let first = receipt(
        block_on(manager.execute(&harness.host(), &first_send, &context("parent-id", "op-first", 2)))
            .expect("a turn that was queued"),
    );
    assert_eq!(first.code, OutcomeCode::MessageQueued);

    env.write_managed("child-id", "communication.json", b"{");

    let replay = receipt(
        block_on(manager.execute(&harness.host(), &first_send, &context("parent-id", "op-first", 3)))
            .expect("the answer the first call already got"),
    );
    assert_eq!(replay.code, first.code);
    assert_eq!(replay.generation, first.generation);
    assert_eq!(replay.event_sequence, first.event_sequence);
    assert_eq!(replay.fingerprint, first.fingerprint);

    let before = env.control("child-id");
    let corrupt_send = send("child-id", "must not queue");
    let unrestricted = block_on(manager.execute(
        &harness.host(),
        &corrupt_send,
        &context("parent-id", "op-corrupt-unrestricted", 4),
    ))
    .expect_err("a corrupt outbox refuses the turn");
    assert_eq!(unrestricted.code, FailureCode::ControlRecordInvalid);
    assert!(!unrestricted.retryable);

    let mut authorized_context = context("parent-id", "op-corrupt-authorized", 5);
    authorized_context.target_authorization = TargetAuthorization::AttachedToRoot(session("parent-id"));
    let authorized = block_on(manager.execute(&harness.host(), &corrupt_send, &authorized_context))
        .expect_err("a corrupt outbox refuses the turn under authority too");
    assert_eq!(authorized.code, FailureCode::ControlRecordInvalid);
    assert!(!authorized.retryable);

    let after = env.control("child-id");
    assert_eq!(before.generation, after.generation);
    assert_eq!(before.queue.len(), after.queue.len());
    assert_eq!(before.operations.len(), after.operations.len());
    assert_eq!(before.queue[0].id, after.queue[0].id);
    assert_eq!(
        before.operations.last().map(|receipt| &receipt.id),
        after.operations.last().map(|receipt| &receipt.id)
    );

    assert_eq!(env.read_managed("child-id", "communication.json"), b"{");
    env.delete_managed("child-id", "communication.json");

    let mut bootstrapping = context("parent-id", "op-missing-ledger", 6);
    bootstrapping.target_authorization = TargetAuthorization::AttachedToRoot(session("parent-id"));
    let queued = receipt(
        block_on(manager.execute(&harness.host(), &send("child-id", "bootstrap message"), &bootstrapping))
            .expect("an outbox that is not there is one that has nothing in it"),
    );
    assert_eq!(queued.code, OutcomeCode::MessageQueued);
}

#[test]
fn manager_fails_closed_when_the_control_lock_is_busy_or_unsupported() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let mut creating = context("parent-id", "busy", 1);
    creating.created_child_id = Some(session("child-id"));

    let holder = env.reopened();
    let mut held = block_on(holder.open_subagent_control_writable(&session("child-id")))
        .expect("a writable hold on the subagent branch");
    let mut control = control_store::Store::new(&mut held, session("child-id"));
    let contended = block_on(control.acquire_lock(harness.clock.as_ref(), harness.timer.as_ref(), &harness.cancel))
        .expect("the other owner's lock");

    assert_eq!(
        block_on(manager.execute(&harness.host(), &create("child", None), &creating))
            .expect_err("a lock somebody else is holding")
            .code,
        FailureCode::ControlLockBusy
    );
    drop(contended);
    drop(control);
    drop(held);

    env.home.faults().refuse_locks();
    let mut unsupported = context("parent-id", "unsupported", 1);
    unsupported.created_child_id = Some(session("child-id"));
    assert_eq!(
        block_on(manager.execute(&harness.host(), &create("child", None), &unsupported))
            .expect_err("a host with no advisory locks at all")
            .code,
        FailureCode::ControlLockUnsupported
    );
}

#[test]
fn ordered_relationship_locks_reject_cycles_after_reload() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-a", "child-b"]);
    let manager = Manager::new(&env.store);

    let mut attaching = context("root-id", "attach-a", 1);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        receipt(
            block_on(manager.execute(
                &harness.host(),
                &relationship_command(RelationshipAction::Attach, "child-a", Some("child-b")),
                &attaching,
            ))
            .expect("a child that took its parent")
        )
        .code,
        OutcomeCode::RelationshipChanged
    );

    let mut closing = context("root-id", "attach-b", 2);
    closing.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Attach, "child-b", Some("child-a")),
            &closing,
        ))
        .expect_err("a parent that already hangs off its own child")
        .code,
        FailureCode::RelationshipCycle
    );
}

#[test]
fn relationship_reparent_and_detach_update_the_canonical_child_edge() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "parent-a", "parent-b", "child-id"]);
    let manager = Manager::new(&env.store);

    for (action, parent_id, operation) in [
        (RelationshipAction::Attach, Some("parent-a"), "attach"),
        (RelationshipAction::Reparent, Some("parent-b"), "reparent"),
        (RelationshipAction::Detach, None, "detach"),
    ] {
        let mut moving = context("root-id", operation, 1);
        moving.relationship_authorization = if matches!(action, RelationshipAction::Detach) {
            RelationshipAuthorization::None
        } else {
            RelationshipAuthorization::Direct
        };
        assert_eq!(
            receipt(
                block_on(manager.execute(
                    &harness.host(),
                    &relationship_command(action, "child-id", parent_id),
                    &moving,
                ))
                .expect("a child that moved")
            )
            .code,
            OutcomeCode::RelationshipChanged
        );
    }

    let looked = inspection(
        block_on(manager.execute(
            &harness.host(),
            &inspect_sections("child-id", 10, &[InspectSection::Relationship]),
            &context("root-id", "inspect", 2),
        ))
        .expect("what the child says about its parent"),
    );
    assert!(looked.relationship_selected);
    assert_eq!(looked.parent_id, None);
}

/// Two managers over independent stores that both go through the whole lock, load, mutate and
/// save cycle prove the same thing: the second one reloads what the first committed rather than
/// writing over it. See the note on
/// [`competing_policy_admissions_cannot_cross_the_capacity_budget`].
#[test]
fn concurrent_control_mutations_preserve_every_queued_message() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let manager = Manager::new(&env.store);
    let mut creating = context("parent-id", "create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("child", None), &creating)).expect("a child that was started");

    for (operation, content) in [("send-a", "message a"), ("send-b", "message b")] {
        let sender = env.reopened();
        let competing = Manager::new(&sender);
        assert_eq!(
            receipt(
                block_on(competing.execute(
                    &harness.host(),
                    &send("child-id", content),
                    &context("parent-id", operation, 2),
                ))
                .expect("a turn that was queued")
            )
            .code,
            OutcomeCode::MessageQueued
        );
    }

    let inspected = inspection(
        block_on(manager.execute(
            &harness.host(),
            &inspect_sections("child-id", 10, &[InspectSection::Messages]),
            &context("parent-id", "inspect", 3),
        ))
        .expect("a reading of the child"),
    );
    let queued: Vec<&str> = inspected
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(queued.len(), 2);
    assert!(queued.contains(&"message a"));
    assert!(queued.contains(&"message b"));
}

/// Two attaches that would close a loop, each over its own store, the way the
/// reference races them across threads and again across processes.
#[test]
fn competing_inverse_attaches_cannot_commit_a_relationship_cycle() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-a", "child-b"]);

    let mut first = context("root-id", "attach-a", 1);
    first.relationship_authorization = RelationshipAuthorization::Direct;
    let one = env.reopened();
    assert_eq!(
        receipt(
            block_on(Manager::new(&one).execute(
                &harness.host(),
                &relationship_command(RelationshipAction::Attach, "child-a", Some("child-b")),
                &first,
            ))
            .expect("a child that took its parent")
        )
        .code,
        OutcomeCode::RelationshipChanged
    );

    let mut second = context("root-id", "attach-b", 1);
    second.relationship_authorization = RelationshipAuthorization::Direct;
    let other = env.reopened();
    assert_eq!(
        block_on(Manager::new(&other).execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Attach, "child-b", Some("child-a")),
            &second,
        ))
        .expect_err("the one that got there second closes a loop")
        .code,
        FailureCode::RelationshipCycle
    );
}

/// Which file sync of a half-written index entry is the one that cannot be
/// told apart from a crash, counted the way [`CONTROL_RECORD_SYNC`] is.
const INDEX_PENDING_SYNC: u32 = 2;

/// Two readers over independent stores prove the same convergence: whichever of them gets there
/// first recovers the transaction, and both see the same relationship afterwards.
#[test]
fn competing_readers_converge_while_recovering_one_pending_relationship_transaction() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["recovery-root", "recovery-child"]);
    let manager = Manager::new(&env.store);
    let root = session("recovery-root");
    let child = SubagentId::new("recovery-child").expect("a child id");

    let mut attaching = context("recovery-root", "recovery-attach", 1);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    block_on(manager.execute(
        &harness.host(),
        &relationship_command(RelationshipAction::Attach, "recovery-child", Some("recovery-root")),
        &attaching,
    ))
    .expect("a child that took its parent");

    let index = RelationshipIndex::new(&env.store, &root);
    assert!(
        block_on(index.remove_child(&child, &harness.host())).expect("a child that was there"),
        "the child was in the index to begin with"
    );
    env.home.faults().fail_file_sync_at(INDEX_PENDING_SYNC);
    assert_eq!(
        block_on(index.ensure_child(&child, &harness.host()))
            .expect_err("an entry that landed or did not, and which cannot be told"),
        IndexError::StoreUnavailable
    );
    env.home.faults().heal();

    for _ in 0..2 {
        let reader = env.reopened();
        let snapshot = block_on(Manager::new(&reader).snapshot(&harness.host(), &TreeQuery::new(root.clone())))
            .expect("a page of the tree");
        assert_eq!(
            snapshot
                .nodes
                .iter()
                .map(|node| node.child_id.clone())
                .collect::<Vec<_>>(),
            vec![session("recovery-child")],
            "both readers see the relationship the pending entry was for"
        );
    }

    let page = block_on(index.page(
        None,
        trogonai_harness_subagent::PageLimit::new(10).expect("a page size"),
        trogonai_harness_subagent::relationship_index::ScanLimit::new(MAX_CANDIDATE_READS).expect("a scan budget"),
    ))
    .expect("a page of who might still be there");
    assert_eq!(page.candidates.len(), 1, "one entry, recovered once");
    assert_eq!(page.candidates[0].child_id, child);
}

/// The lock is the same lock whoever holds it, so the second owner here is a second store over
/// the same home, the way
/// [`control_queue_admission_remains_available_while_another_owner_holds_the_session_lock`]
/// does it.
#[test]
fn independent_delivery_queries_cannot_cross_a_held_lock_detach_or_reparent() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["process-parent-a", "process-parent-b", "process-child"]);
    let manager = Manager::new(&env.store);
    let child = session("process-child");

    let mut creating = context("process-parent-a", "process-delivery-create", 1);
    creating.created_child_id = Some(child.clone());
    block_on(manager.execute(&harness.host(), &create("process delivery race", None), &creating))
        .expect("a child that was started");
    block_on(manager.execute(
        &harness.host(),
        &send("process-parent-a", "private delivery"),
        &context("process-child", "process-private-delivery", 2),
    ))
    .expect("a turn that was queued");

    let deliveries = communication_manager::Manager::new(&env.store);
    let surface = ConsumerId::new("human-after-busy").expect("a consumer name");
    let model = ConsumerId::new("parent-after-busy").expect("a consumer name");
    let to_a = DeliveryRoute {
        owner_session_id: &child,
        consumer_id: &surface,
        target_session_id: &session("process-parent-a"),
    };
    let to_a_model = DeliveryRoute {
        owner_session_id: &child,
        consumer_id: &model,
        target_session_id: &session("process-parent-a"),
    };
    let ten = PageLimit::new(10).expect("a page size");

    let holder = env.reopened();
    let mut held =
        block_on(holder.open_subagent_control_writable(&child)).expect("a writable hold on the subagent branch");
    let mut outbox = communication_store::Store::new(&mut held, child.clone());
    let contended = block_on(outbox.acquire_lock(harness.clock.as_ref(), harness.timer.as_ref(), &harness.cancel))
        .expect("the other owner's lock");

    assert_eq!(
        block_on(deliveries.page(&harness.host(), to_a, None, ten)).expect_err("a lock somebody else is holding"),
        communication_manager::Error::LockBusy
    );
    assert_eq!(
        block_on(deliveries.prepare_parent_boundary(
            &harness.host(),
            to_a_model,
            ParentDeliveryState::TurnBoundary,
            None,
        ))
        .expect_err("a lock somebody else is holding"),
        communication_manager::Error::LockBusy
    );
    drop(contended);
    drop(outbox);
    drop(held);

    assert_eq!(
        block_on(deliveries.page(&harness.host(), to_a, None, ten))
            .expect("a page the parent may read")
            .deliveries
            .len(),
        1
    );
    assert!(matches!(
        block_on(deliveries.prepare_parent_boundary(
            &harness.host(),
            to_a_model,
            ParentDeliveryState::TurnBoundary,
            None,
        ))
        .expect("a decision about a parent between turns"),
        BoundaryProjection::Inject { .. }
    ));

    env.write_control("process-child", |record| {
        record.parent_id = Some(session("process-parent-b"));
    });
    assert_eq!(
        block_on(deliveries.page(&harness.host(), to_a, None, ten))
            .expect_err("a parent the child no longer hangs off"),
        communication_manager::Error::InvalidRequest
    );

    block_on(manager.execute(
        &harness.host(),
        &send("process-parent-b", "private delivery b"),
        &context("process-child", "process-private-delivery-b", 3),
    ))
    .expect("a turn that was queued");
    let to_b = DeliveryRoute {
        owner_session_id: &child,
        consumer_id: &model,
        target_session_id: &session("process-parent-b"),
    };
    env.write_control("process-child", |record| {
        record.parent_id = None;
    });
    assert_eq!(
        block_on(deliveries.prepare_parent_boundary(&harness.host(), to_b, ParentDeliveryState::TurnBoundary, None,))
            .expect_err("a parent the child no longer hangs off"),
        communication_manager::Error::InvalidRequest
    );
}

#[test]
fn authority_persistence_reads_canonical_state_after_reopening_and_rejects_missing_sessions() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root", "child"]);
    write_canonical_parent(&harness, &env, "child", "root");
    let reopened = env.reopened();
    let persistence = NativeAuthorityPersistence::new(&reopened);
    let record = block_on(persistence.load_control(&session("child")))
        .expect("canonical read")
        .expect("persisted control");
    assert_eq!(record.child_id, session("child"));
    assert_eq!(record.parent_id, Some(session("root")));
    assert!(block_on(persistence.load_control(&session("root"))).unwrap().is_none());
    let authority = block_on(persistence.load_authority(&session("root"))).unwrap();
    assert_eq!(authority.generation, 0);
    assert!(matches!(
        block_on(persistence.load_control(&session("missing"))),
        Err(ResolveError::ChildNotAttached)
    ));
    assert!(matches!(
        block_on(persistence.load_authority(&session("missing"))),
        Err(ResolveError::ChildNotAttached)
    ));
}

#[test]
fn scoped_reservations_reopen_and_refuse_wrong_root_and_missing_sessions() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root", "other"]);
    let host = harness.host();
    let persistence = NativeReservationPersistence::new(&env.store);
    let mut tx = block_on(block_on(persistence.open(&session("root"))).unwrap().lock(&host)).unwrap();
    assert!(block_on(tx.load_optional()).unwrap().is_none());
    let epoch = block_on(issue_locked_manager_operation_identity(
        &mut tx,
        &session("root"),
        "invocation",
        OperationIdentitySource::Model,
    ))
    .unwrap();
    assert_eq!(
        block_on(issue_locked_manager_operation_identity(
            &mut tx,
            &session("root"),
            "invocation",
            OperationIdentitySource::Model
        ))
        .unwrap(),
        epoch
    );
    assert!(matches!(
        block_on(tx.save(&create_store::Record::new(session("other")))),
        Err(create_store::SaveError::IdentityMismatch)
    ));
    drop(tx);
    let reopened = env.reopened();
    let persistence = NativeReservationPersistence::new(&reopened);
    let mut tx = block_on(block_on(persistence.open(&session("root"))).unwrap().lock(&host)).unwrap();
    assert_eq!(
        block_on(tx.load_optional()).unwrap().unwrap().identity_epoch_high,
        epoch
    );
    assert!(block_on(persistence.open(&session("missing"))).is_err());
}

#[test]
fn scheduler_transaction_shares_control_lock_and_persists_both_records() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root", "child"]);
    write_canonical_parent(&harness, &env, "child", "root");
    let host = harness.host();
    let persistence = NativeSchedulerPersistence::new(&env.store);
    let mut tx = block_on(block_on(persistence.open(&session("child"))).unwrap().lock(&host)).unwrap();
    let reopened = env.reopened();
    let other = NativeSchedulerPersistence::new(&reopened);
    assert!(matches!(
        block_on(block_on(other.open(&session("child"))).unwrap().lock(&host)),
        Err(control_store::LockError::Busy)
    ));
    let record = block_on(ControlRecords::load(&mut tx)).unwrap();
    block_on(ControlRecords::save(&mut tx, &record)).unwrap();
    let ledger = Ledger::new(session("child"));
    block_on(LedgerRecords::save(&mut tx, &ledger)).unwrap();
    assert!(matches!(
        block_on(LedgerRecords::save(&mut tx, &Ledger::new(session("root")))),
        Err(communication_store::SaveError::IdentityMismatch)
    ));
    drop(tx);
    let mut tx = block_on(block_on(other.open(&session("child"))).unwrap().lock(&host)).unwrap();
    assert_eq!(block_on(ControlRecords::load(&mut tx)).unwrap(), record);
    assert_eq!(block_on(LedgerRecords::load(&mut tx)).unwrap(), ledger);
    assert!(block_on(other.open(&session("missing"))).is_err());
    drop(tx);
    env.home.faults().refuse_locks();
    assert!(matches!(
        block_on(block_on(other.open(&session("child"))).unwrap().lock(&host)),
        Err(control_store::LockError::Unsupported)
    ));
}

struct CountingRelationships<'a> {
    sessions: &'a SessionStore,
    calls: std::rc::Rc<std::cell::Cell<usize>>,
}
impl trogonai_harness_subagent::relationship_persistence::RelationshipPersistence for CountingRelationships<'_> {
    fn relationships<'a>(
        &'a self,
        parent: &'a SessionId,
    ) -> Box<dyn trogonai_harness_subagent::relationship_persistence::RelationshipRecords + 'a> {
        self.calls.set(self.calls.get() + 1);
        Box::new(trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
            self.sessions,
            parent,
        ))
    }
}

use trogonai_harness_session::subagent_control::{
    SubagentBootstrapError, SubagentBootstrapMetadata, SubagentControlError,
};
use trogonai_harness_subagent::manager_persistence::{ManagerPersistence, ScopeError};
use trogonai_harness_subagent::scheduler_persistence::SchedulerTransaction;
#[async_trait::async_trait(?Send)]
impl ManagerPersistence for CountingRelationships<'_> {
    async fn read(&self, id: &SessionId) -> Result<Box<dyn SchedulerTransaction + '_>, SubagentControlError> {
        self.calls.set(self.calls.get() + 1);
        ManagerPersistence::read(self.sessions, id).await
    }
    async fn lock(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + '_>, ScopeError> {
        self.calls.set(self.calls.get() + 1);
        ManagerPersistence::lock(self.sessions, host, id).await
    }
    async fn bootstrap(&self, id: &SessionId) -> Result<SubagentBootstrapMetadata, SubagentBootstrapError> {
        ManagerPersistence::bootstrap(self.sessions, id).await
    }
    async fn invalidate(
        &self,
        host: &SessionHost<'_>,
    ) -> Result<(), trogonai_harness_session::listing::IndexWriteError> {
        ManagerPersistence::invalidate(self.sessions, host).await
    }
    async fn history(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<trogonai_harness_session::HistoryPage, trogonai_harness_session::history_page::LoadHistoryPageError>
    {
        ManagerPersistence::history(self.sessions, host, id, cursor, limit).await
    }
}

#[test]
fn injected_manager_fails_closed_when_the_control_lock_is_busy_or_unsupported() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let injected = CountingRelationships {
        sessions: &env.store,
        calls: Default::default(),
    };
    let manager = Manager::with_backend(&injected, Default::default());
    let mut creating = context("parent-id", "busy", 1);
    creating.created_child_id = Some(session("child-id"));

    let holder = env.reopened();
    let mut held = block_on(holder.open_subagent_control_writable(&session("child-id")))
        .expect("a writable hold on the subagent branch");
    let mut control = control_store::Store::new(&mut held, session("child-id"));
    let contended = block_on(control.acquire_lock(harness.clock.as_ref(), harness.timer.as_ref(), &harness.cancel))
        .expect("the other owner's lock");

    assert_eq!(
        block_on(manager.execute(&harness.host(), &create("child", None), &creating))
            .expect_err("a lock somebody else is holding")
            .code,
        FailureCode::ControlLockBusy
    );
    drop(contended);
    drop(control);
    drop(held);

    env.home.faults().refuse_locks();
    let mut unsupported = context("parent-id", "unsupported", 1);
    unsupported.created_child_id = Some(session("child-id"));
    assert_eq!(
        block_on(manager.execute(&harness.host(), &create("child", None), &unsupported))
            .expect_err("a host with no advisory locks at all")
            .code,
        FailureCode::ControlLockUnsupported
    );
}

#[test]
fn injected_indeterminate_control_replacement_is_reconciled_before_publication() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let capture = PublishCapture::default();
    let injected = CountingRelationships {
        sessions: &env.store,
        calls: Default::default(),
    };
    let manager = Manager::with_backend(
        &injected,
        trogonai_harness_subagent::manager::Options {
            publisher: Some(&capture),
        },
    );
    let mut creating = context("parent-id", "create", 1);
    creating.created_child_id = Some(session("child-id"));

    env.home.faults().fail_dir_sync_at(CONTROL_RECORD_SYNC);
    let created = receipt(
        block_on(manager.execute(&harness.host(), &create("child", None), &creating))
            .expect("a child that was started"),
    );

    assert_eq!(created.code, OutcomeCode::Created);
    assert!(
        env.home.faults().dir_syncs() > CONTROL_RECORD_SYNC,
        "the sync that could not be told apart from a crash is gone back to"
    );
    assert_eq!(capture.calls(), 1, "what committed is published once");
    assert_eq!(capture.generation(), created.generation);
    assert_eq!(
        env.control("child-id").generation,
        created.generation,
        "one record, at the generation that was published"
    );
}

#[test]
fn injected_message_admission_rejects_corrupt_communication_before_control_mutation() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["parent-id", "child-id"]);
    let injected = CountingRelationships {
        sessions: &env.store,
        calls: Default::default(),
    };
    let manager = Manager::with_backend(&injected, Default::default());

    let mut creating = context("parent-id", "op-create", 1);
    creating.created_child_id = Some(session("child-id"));
    block_on(manager.execute(&harness.host(), &create("worker", None), &creating)).expect("a child that was started");

    let first_send = send("child-id", "first message");
    let first = receipt(
        block_on(manager.execute(&harness.host(), &first_send, &context("parent-id", "op-first", 2)))
            .expect("a turn that was queued"),
    );
    assert_eq!(first.code, OutcomeCode::MessageQueued);

    env.write_managed("child-id", "communication.json", b"{");

    let replay = receipt(
        block_on(manager.execute(&harness.host(), &first_send, &context("parent-id", "op-first", 3)))
            .expect("the answer the first call already got"),
    );
    assert_eq!(replay.code, first.code);
    assert_eq!(replay.generation, first.generation);
    assert_eq!(replay.event_sequence, first.event_sequence);
    assert_eq!(replay.fingerprint, first.fingerprint);

    let before = env.control("child-id");
    let corrupt_send = send("child-id", "must not queue");
    let unrestricted = block_on(manager.execute(
        &harness.host(),
        &corrupt_send,
        &context("parent-id", "op-corrupt-unrestricted", 4),
    ))
    .expect_err("a corrupt outbox refuses the turn");
    assert_eq!(unrestricted.code, FailureCode::ControlRecordInvalid);
    assert!(!unrestricted.retryable);

    let mut authorized_context = context("parent-id", "op-corrupt-authorized", 5);
    authorized_context.target_authorization = TargetAuthorization::AttachedToRoot(session("parent-id"));
    let authorized = block_on(manager.execute(&harness.host(), &corrupt_send, &authorized_context))
        .expect_err("a corrupt outbox refuses the turn under authority too");
    assert_eq!(authorized.code, FailureCode::ControlRecordInvalid);
    assert!(!authorized.retryable);

    let after = env.control("child-id");
    assert_eq!(before.generation, after.generation);
    assert_eq!(before.queue.len(), after.queue.len());
    assert_eq!(before.operations.len(), after.operations.len());
    assert_eq!(before.queue[0].id, after.queue[0].id);
    assert_eq!(
        before.operations.last().map(|receipt| &receipt.id),
        after.operations.last().map(|receipt| &receipt.id)
    );

    assert_eq!(env.read_managed("child-id", "communication.json"), b"{");
    env.delete_managed("child-id", "communication.json");

    let mut bootstrapping = context("parent-id", "op-missing-ledger", 6);
    bootstrapping.target_authorization = TargetAuthorization::AttachedToRoot(session("parent-id"));
    let queued = receipt(
        block_on(manager.execute(&harness.host(), &send("child-id", "bootstrap message"), &bootstrapping))
            .expect("an outbox that is not there is one that has nothing in it"),
    );
    assert_eq!(queued.code, OutcomeCode::MessageQueued);
}

#[test]
fn injected_ordered_relationship_locks_reject_cycles_after_reload() {
    let harness = Harness::new();
    let env = Env::holding_with(&harness, &["root-id", "child-a", "child-b"]);
    let injected = CountingRelationships {
        sessions: &env.store,
        calls: Default::default(),
    };
    let manager = Manager::with_backend(&injected, Default::default());

    let mut attaching = context("root-id", "attach-a", 1);
    attaching.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        receipt(
            block_on(manager.execute(
                &harness.host(),
                &relationship_command(RelationshipAction::Attach, "child-a", Some("child-b")),
                &attaching,
            ))
            .expect("a child that took its parent")
        )
        .code,
        OutcomeCode::RelationshipChanged
    );

    let mut closing = context("root-id", "attach-b", 2);
    closing.relationship_authorization = RelationshipAuthorization::Direct;
    assert_eq!(
        block_on(manager.execute(
            &harness.host(),
            &relationship_command(RelationshipAction::Attach, "child-b", Some("child-a")),
            &closing,
        ))
        .expect_err("a parent that already hangs off its own child")
        .code,
        FailureCode::RelationshipCycle
    );
}
