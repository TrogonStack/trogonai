use crate::relationship_index::RelationshipIndex;
mod hardness_acceptance_tests;
use std::sync::Arc;

use trogonai_harness_types::SubagentId;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, SessionSummary, WorkspaceRoot};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile};

use crate::communication::{DeliveryContent, DeliveryInput, DeliveryPayload, MAX_TRUSTED_CONTEXT_BYTES};
use crate::configuration::Configuration;
use core::num::NonZeroU32;

use crate::communication::{Ledger, MAX_DELIVERIES, TerminalState};
use crate::communication_store;
use crate::control_store::{self, Record};
use crate::lifecycle::{Mode, State};
use crate::limits::MAX_MESSAGE_BYTES;
use crate::name::{OperationId, SubagentName};
use crate::notification::{NotificationPolicy, NotificationPolicyInput};

use super::*;

/// What a session an older runtime wrote and nobody has touched since looks like.
fn snapshot(id: &str) -> Vec<u8> {
    format!(
            r#"{{"schema_version":2,"id":"{id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":0,"total_output_tokens":0}}"#
        )
        .into_bytes()
}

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
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("model-from-settings").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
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

/// A home holding a set of sessions, which a store can be opened over as
/// many times as a test needs.
struct World {
    home: Arc<MemoryPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
}

impl World {
    /// A home holding one session per name, written but not yet listed.
    ///
    /// A session only reaches the index when a turn of it is committed, and
    /// a migration walks the index rather than the directory, so what is
    /// listed is the test's to say.
    fn holding(names: &[String]) -> Self {
        let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
        for name in names {
            sessions.put_dir(name, FileMode::PRIVATE_DIR).put_file(
                MANIFEST_FILE,
                snapshot(name),
                FileMode::PRIVATE_FILE,
            );
        }
        let world = Self { home, sessions };
        world.index(&[]);
        world
    }

    /// The index as committing a turn of each of these sessions leaves it.
    fn index(&self, names: &[String]) {
        let mut rows = Vec::new();
        for name in names {
            let mut row = SessionSummary::new(session(name), UnixMillis::new(100), UnixMillis::new(100), 1);
            row.workspace_root = Some(workspace());
            rows.push(row);
        }
        self.sessions.put_file(
            INDEX_FILE,
            SessionIndex::new(rows).encode().into_bytes(),
            FileMode::PRIVATE_FILE,
        );
    }

    /// This runtime, or the next one.
    async fn store(&self) -> SessionStore {
        let root = SessionsRoot::from_home(self.home.as_ref(), "/home/ada", OpenMode::Writable)
            .await
            .expect("a root under a fresh home");
        SessionStore::new(root, workspace(), Arc::new(Settings))
    }
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn child(raw: &str) -> SubagentId {
    SubagentId::new(raw).expect("a child id")
}

fn operation(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn names(of: &[&str]) -> Vec<String> {
    of.iter().map(|name| (*name).to_owned()).collect()
}

fn numbered(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|index| format!("{prefix}-{index:03}")).collect()
}

fn child_record(child_id: &str, parent_id: Option<&str>) -> Record {
    Record {
        child_id: session(child_id),
        generation: 0,
        parent_id: parent_id.map(session),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("research").expect("a subagent name"),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: crate::configuration::ChildAccess::Full,
            isolation: crate::configuration::ChildIsolation::Shared,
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

async fn store_control(sessions: &SessionStore, record: &Record) {
    let mut capability = sessions
        .open_subagent_control_writable(&record.child_id)
        .await
        .expect("a writable subagent branch");
    control_store::Store::new(&mut capability, record.child_id.clone())
        .save(record)
        .await
        .expect("a saved control record");
}

/// One persistent child of `parent_id`, written down and indexed.
async fn adopt(sessions: &SessionStore, host: &SessionHost<'_>, parent_id: &str, child_id: &str) {
    store_control(sessions, &child_record(child_id, Some(parent_id))).await;
    RelationshipIndex::new(sessions, &session(parent_id))
        .ensure_child(&child(child_id), host)
        .await
        .expect("an indexed child");
}

/// One thing a child said to its parent.
async fn say(
    sessions: &SessionStore,
    host: &SessionHost<'_>,
    child_id: &str,
    parent_id: &str,
    operation_id: &str,
    text: &str,
) {
    publish(
        sessions,
        host,
        child_id,
        DeliveryInput {
            id: operation(operation_id),
            source_id: session(child_id),
            target_id: session(parent_id),
            work_id: None,
            operation_id: None,
            operation_identity_admitted: false,
            timestamp_ms: UnixMillis::new(1_000),
            payload: DeliveryPayload::Message(DeliveryContent::new(text).expect("what a child said")),
        },
    )
    .await;
}

async fn publish(sessions: &SessionStore, host: &SessionHost<'_>, child_id: &str, input: DeliveryInput) {
    communication_manager::Manager::new(sessions)
        .publish(host, &session(child_id), input)
        .await
        .expect("a published delivery");
}

fn reader(raw: &str) -> ConsumerId {
    ConsumerId::new(raw).expect("a consumer id")
}

fn route<'route>(
    owner: &'route SessionId,
    consumer_id: &'route ConsumerId,
    target: &'route SessionId,
) -> DeliveryRoute<'route> {
    DeliveryRoute {
        owner_session_id: owner,
        consumer_id,
        target_session_id: target,
    }
}

fn bounded_limits(turn: usize, relationship_scan: usize) -> PrepareLimits {
    PrepareLimits {
        turn: PageLimit::new(turn).expect("a page limit"),
        relationship_scan: ScanLimit::new(relationship_scan).expect("a scan limit"),
    }
}

/// What is filed as one child's record, read straight off the disk.
async fn ledger_of(sessions: &SessionStore, child_id: &str) -> Ledger {
    let mut capability = sessions
        .open_subagent_control_read_only(&session(child_id))
        .await
        .expect("a readable subagent branch");
    communication_store::Store::new(&mut capability, session(child_id))
        .load()
        .await
        .expect("a communication record")
}

/// A record written past the manager, for the shapes it will not publish.
async fn save_ledger(sessions: &SessionStore, host: &SessionHost<'_>, child_id: &str, ledger: &Ledger) {
    let mut capability = sessions
        .open_subagent_control_writable(&session(child_id))
        .await
        .expect("a writable subagent branch");
    let mut store = communication_store::Store::new(&mut capability, session(child_id));
    let lock = store
        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
        .await
        .expect("the writer lock");
    store.save(ledger).await.expect("a saved record");
    drop(lock);
}

/// What the reader a human uses sees of one child's record.
async fn human_page(
    sessions: &SessionStore,
    host: &SessionHost<'_>,
    child_id: &str,
    parent_id: &str,
    limit: usize,
) -> Result<crate::communication::Page, communication_manager::Error> {
    let owner = session(child_id);
    let human = reader("human");
    let target = session(parent_id);
    communication_manager::Manager::new(sessions)
        .page(
            host,
            route(&owner, &human, &target),
            None,
            DeliveryPageLimit::new(limit).expect("a page limit"),
        )
        .await
}

#[test]
fn one_thing_a_child_said_becomes_one_envelope_that_is_delivered_only_once() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child").await;
        say(&sessions, &host, "child", "parent", "op-message", "child status").await;
        let projector = Projector::with_persistence(&sessions, &sessions);

        let first = projector.prepare(&host, &parent).await.expect("a prepared turn");
        assert!(first.content.contains("<subagent_deliveries"));
        assert!(first.content.contains("child status"));
        assert_eq!(first.acknowledgements.len(), 1);
        assert_eq!(first.acknowledgements[0].child_id.as_str(), "child");
        assert_eq!(first.acknowledgements[0].target_session_id.as_str(), "parent");

        let repeated = projector.prepare(&host, &parent).await.expect("the same turn again");
        assert_eq!(
            repeated.content, first.content,
            "nothing is delivered until the turn that took it in says so"
        );

        projector.acknowledge(&host, &first.acknowledgements).await;
        projector.acknowledge(&host, &first.acknowledgements).await;
        assert!(
            projector.prepare(&host, &parent).await.is_none(),
            "acknowledging twice does not undeliver what was delivered"
        );

        let human = human_page(&sessions, &host, "child", "parent", 10)
            .await
            .expect("a page for a human reader");
        assert_eq!(
            human.deliveries.len(),
            1,
            "what the parent took in stays in the record for anybody else reading it"
        );
    });
}

#[test]
fn an_approval_too_long_to_render_whole_goes_in_before_what_came_after_it() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child").await;
        let label = "\u{1}".repeat(4 * 1024);
        publish(
            &sessions,
            &host,
            "child",
            DeliveryInput {
                id: operation("escape-heavy-approval"),
                source_id: session("child"),
                target_id: parent.clone(),
                work_id: Some(operation("approval-work")),
                operation_id: Some(operation("approval-operation")),
                operation_identity_admitted: true,
                timestamp_ms: UnixMillis::new(1),
                payload: DeliveryPayload::Approval(DeliveryContent::new(label).expect("what a child is asking for")),
            },
        )
        .await;
        say(
            &sessions,
            &host,
            "child",
            "parent",
            "delivery-after-approval",
            "progress after bounded approval",
        )
        .await;
        let projector = Projector::with_persistence(&sessions, &sessions);

        let approval = projector.prepare(&host, &parent).await.expect("a prepared turn");
        assert!(approval.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
        assert_eq!(approval.acknowledgements.len(), 1);
        assert_eq!(
            approval.acknowledgements[0].delivery.delivery_id.as_str(),
            "escape-heavy-approval"
        );
        assert!(approval.content.contains("\"truncated\":true"));
        assert!(approval.content.contains("\"total_bytes\":4096"));
        assert!(approval.content.contains("\"source_id\":\"child\""));
        assert!(approval.content.contains("\"target_id\":\"parent\""));
        assert!(approval.content.contains("\"work_id\":\"approval-work\""));
        assert!(approval.content.contains("\"operation_id\":\"approval-operation\""));
        assert!(
            !approval.content.contains("delivery-after-approval"),
            "an approval that fills the block leaves no room for what came after it"
        );
        projector.acknowledge(&host, &approval.acknowledgements).await;

        let human = human_page(&sessions, &host, "child", "parent", 1)
            .await
            .expect("a page for a human reader");
        assert_eq!(human.deliveries.len(), 1);
        assert_eq!(human.deliveries[0].id.as_str(), "escape-heavy-approval");

        let progress = projector.prepare(&host, &parent).await.expect("the turn after it");
        assert_eq!(progress.acknowledgements.len(), 1);
        assert_eq!(
            progress.acknowledgements[0].delivery.delivery_id.as_str(),
            "delivery-after-approval"
        );
        assert!(progress.content.contains("progress after bounded approval"));
        assert!(!progress.content.contains("escape-heavy-approval"));
        projector.acknowledge(&host, &progress.acknowledgements).await;
        assert!(projector.prepare(&host, &parent).await.is_none());
    });
}

#[test]
fn what_fell_off_the_front_of_the_record_is_announced_as_a_gap_before_what_survived_it() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child").await;

        let mut ledger = Ledger::new(session("child"));
        ledger
            .append_delivery(DeliveryInput {
                id: operation("evicted-parent-message"),
                source_id: session("child"),
                target_id: parent.clone(),
                work_id: None,
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms: UnixMillis::new(1),
                payload: DeliveryPayload::Message(DeliveryContent::new("evicted").expect("what a child said")),
            })
            .expect("an appended delivery");
        for index in 0..MAX_DELIVERIES {
            ledger
                .append_delivery(DeliveryInput {
                    id: operation(&format!("other-target-{index}")),
                    source_id: session("child"),
                    target_id: session("other-parent"),
                    work_id: None,
                    operation_id: None,
                    operation_identity_admitted: false,
                    timestamp_ms: UnixMillis::new(i64::try_from(index).expect("a count") + 2),
                    payload: DeliveryPayload::Interval {
                        state: State::Running,
                        coalesced_ticks: NonZeroU32::new(1).expect("one tick"),
                    },
                })
                .expect("an appended delivery");
        }
        ledger
            .append_delivery(DeliveryInput {
                id: operation("retained-parent-terminal"),
                source_id: session("child"),
                target_id: parent.clone(),
                work_id: None,
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms: UnixMillis::new(i64::try_from(MAX_DELIVERIES).expect("a count") + 2),
                payload: DeliveryPayload::Terminal(TerminalState::Completed),
            })
            .expect("an appended delivery");
        save_ledger(&sessions, &host, "child", &ledger).await;

        let projector = Projector::with_persistence(&sessions, &sessions);
        let gap = projector.prepare(&host, &parent).await.expect("a prepared turn");
        assert_eq!(gap.acknowledgements.len(), 1);
        assert!(gap.acknowledgements[0].delivery.names_retention_gap());
        assert!(gap.content.contains("\"retention_gap\""));
        assert!(!gap.content.contains("retained-parent-terminal"));
        projector.acknowledge(&host, &gap.acknowledgements).await;

        let restarted = world.store().await;
        let terminal = Projector::with_persistence(&restarted, &restarted)
            .prepare(&host, &parent)
            .await
            .expect("the turn after the gap");
        assert!(terminal.content.contains("retained-parent-terminal"));
        assert!(!terminal.content.contains("\"retention_gap\""));
    });
}

#[test]
fn two_things_one_child_said_arrive_in_the_order_it_said_them() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child").await;
        say(&sessions, &host, "child", "parent", "op-first", "first update").await;
        say(&sessions, &host, "child", "parent", "op-second", "second update").await;
        let projector = Projector::with_persistence(&sessions, &sessions);

        let prepared = projector.prepare(&host, &parent).await.expect("a prepared turn");
        assert_eq!(prepared.acknowledgements.len(), 2);
        assert_eq!(prepared.acknowledgements[0].delivery.delivery_id.as_str(), "op-first");
        assert_eq!(prepared.acknowledgements[1].delivery.delivery_id.as_str(), "op-second");
        let first = prepared.content.find("first update").expect("the first");
        let second = prepared.content.find("second update").expect("the second");
        assert!(first < second);

        let replay = projector.prepare(&host, &parent).await.expect("the same turn again");
        assert_eq!(replay, prepared);

        projector.acknowledge(&host, &prepared.acknowledgements).await;
        assert!(projector.prepare(&host, &parent).await.is_none());
    });
}

#[test]
fn a_child_whose_next_delivery_will_not_fit_does_not_starve_the_child_after_it() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child-a", "child-b"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child-a").await;
        adopt(&sessions, &host, "parent", "child-b").await;
        say(
            &sessions,
            &host,
            "child-a",
            "parent",
            "op-a-first",
            &"a".repeat(9 * 1024),
        )
        .await;
        say(
            &sessions,
            &host,
            "child-a",
            "parent",
            "op-a-second",
            &"b".repeat(9 * 1024),
        )
        .await;
        say(&sessions, &host, "child-b", "parent", "op-b", "fair child update").await;
        let projector = Projector::with_persistence(&sessions, &sessions);

        let (prepared, counters) = projector.prepare_counted(&host, &parent).await;
        let prepared = prepared.expect("a prepared turn");
        assert!(prepared.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
        assert_eq!(counters.delivery_candidates, 3);
        assert_eq!(prepared.acknowledgements.len(), 2);
        assert_eq!(prepared.acknowledgements[0].delivery.delivery_id.as_str(), "op-a-first");
        assert_eq!(prepared.acknowledgements[1].delivery.delivery_id.as_str(), "op-b");
        assert!(prepared.content.contains("fair child update"));
        assert!(!prepared.content.contains("op-a-second"));

        projector.acknowledge(&host, &prepared.acknowledgements).await;
        let deferred = projector
            .prepare(&host, &parent)
            .await
            .expect("the turn that takes what did not fit");
        assert_eq!(deferred.acknowledgements.len(), 1);
        assert_eq!(
            deferred.acknowledgements[0].delivery.delivery_id.as_str(),
            "op-a-second"
        );
    });
}

#[test]
fn a_message_too_long_for_one_turn_resumes_at_the_byte_the_last_turn_stopped_at() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child").await;
        let content = "x".repeat(MAX_MESSAGE_BYTES);
        say(&sessions, &host, "child", "parent", "op-large-message", &content).await;
        let projector = Projector::with_persistence(&sessions, &sessions);

        let first = projector.prepare(&host, &parent).await.expect("a prepared turn");
        assert_eq!(first.acknowledgements.len(), 1);
        assert!(first.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
        assert_eq!(first.acknowledgements[0].delivery.start_offset, 0);
        assert!(first.acknowledgements[0].delivery.end_offset < first.acknowledgements[0].delivery.total_bytes);

        let replay = projector.prepare(&host, &parent).await.expect("the same part again");
        assert_eq!(replay, first);
        assert!(
            ledger_of(&sessions, "child").await.cursors().is_empty(),
            "an unacknowledged part leaves no mark on the record"
        );

        projector.acknowledge(&host, &first.acknowledgements).await;
        let persisted = ledger_of(&sessions, "child").await;
        assert_eq!(persisted.cursors().len(), 1);
        assert_eq!(
            persisted.cursors()[0]
                .partial
                .expect("a reader part way through one message")
                .offset
                .get(),
            first.acknowledgements[0].delivery.end_offset
        );

        let mut expected_offset = first.acknowledgements[0].delivery.end_offset;
        let mut part_count = 1;
        while let Some(next) = projector.prepare(&host, &parent).await {
            assert_eq!(next.acknowledgements.len(), 1);
            assert_eq!(next.acknowledgements[0].delivery.start_offset, expected_offset);
            expected_offset = next.acknowledgements[0].delivery.end_offset;
            projector.acknowledge(&host, &next.acknowledgements).await;
            part_count += 1;
        }
        assert!(part_count > 1);
        assert_eq!(expected_offset, u64::try_from(content.len()).expect("a length"));

        let human = human_page(&sessions, &host, "child", "parent", 1)
            .await
            .expect("a page for a human reader");
        assert_eq!(
            human.deliveries[0].payload,
            DeliveryPayload::Message(DeliveryContent::new(&content).expect("what was said")),
            "what the parent read in parts is one whole message in the record"
        );
    });
}

#[test]
fn children_are_read_in_name_order_rather_than_the_order_they_were_adopted_in() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child-a", "child-b"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child-b").await;
        adopt(&sessions, &host, "parent", "child-a").await;
        say(&sessions, &host, "child-b", "parent", "op-b", "from child b").await;
        say(&sessions, &host, "child-a", "parent", "op-a", "from child a").await;

        let prepared = Projector::with_persistence(&sessions, &sessions)
            .prepare(&host, &parent)
            .await
            .expect("a prepared turn");
        assert!(prepared.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
        let index_a = prepared.content.find("from child a").expect("child a");
        let index_b = prepared.content.find("from child b").expect("child b");
        assert!(index_a < index_b);
        assert_eq!(prepared.acknowledgements.len(), 2);
        assert_eq!(prepared.acknowledgements[0].child_id.as_str(), "child-a");
        assert_eq!(prepared.acknowledgements[1].child_id.as_str(), "child-b");
    });
}

#[test]
fn more_children_than_one_turn_holds_are_taken_in_over_the_turns_after_it() {
    let harness = Harness::new();
    let child_count = MAX_DELIVERY_PAGE + 1;
    let children = numbered("child", child_count);
    let mut all = names(&["parent"]);
    all.extend(children.iter().cloned());
    let world = World::holding(&all);
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        for (index, child_id) in children.iter().enumerate() {
            adopt(&sessions, &host, "parent", child_id).await;
            say(
                &sessions,
                &host,
                child_id,
                "parent",
                &format!("op-{index:03}"),
                &format!("payload-{index:03}"),
            )
            .await;
        }
        let projector = Projector::with_persistence(&sessions, &sessions);

        let (prepared, counters) = projector.prepare_counted(&host, &parent).await;
        let prepared = prepared.expect("a prepared turn");
        assert!(prepared.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
        assert!(!prepared.acknowledgements.is_empty());
        assert!(prepared.acknowledgements.len() <= MAX_DELIVERY_PAGE);
        assert!(counters.delivery_candidates <= MAX_DELIVERY_PAGE);
        assert_eq!(prepared.acknowledgements.len(), counters.accepted_deliveries);
        assert!(counters.child_pages <= counters.delivery_candidates + 1);
        assert!(prepared.content.contains("payload-000"));

        let last_included = prepared.acknowledgements.len() - 1;
        let first_excluded = prepared.acknowledgements.len();
        assert!(prepared.content.contains(&format!("payload-{last_included:03}")));
        assert!(!prepared.content.contains(&format!("payload-{first_excluded:03}")));
        assert_eq!(prepared.acknowledgements[0].child_id.as_str(), "child-000");
        assert_eq!(
            prepared.acknowledgements[last_included].child_id.as_str(),
            format!("child-{last_included:03}")
        );

        let replay = projector.prepare(&host, &parent).await.expect("the same turn again");
        assert_eq!(replay, prepared);

        projector.acknowledge(&host, &prepared.acknowledgements).await;
        let next = projector.prepare(&host, &parent).await.expect("the turn after it");
        assert!(next.content.len() <= MAX_TRUSTED_CONTEXT_BYTES);
        assert!(!next.content.contains("payload-000"));
        assert!(next.content.contains(&format!("payload-{first_excluded:03}")));
        assert_eq!(
            next.acknowledgements[0].child_id.as_str(),
            format!("child-{first_excluded:03}")
        );
    });
}

#[test]
fn the_walk_for_children_stops_at_its_own_budget_rather_than_the_output_budget() {
    let harness = Harness::new();
    let limits = bounded_limits(8, 8);
    let mut all = names(&["parent", "child"]);
    all.extend(numbered("ordinary", limits.relationship_scan.get() + 1));
    let world = World::holding(&all);
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        adopt(&sessions, &host, "parent", "child").await;
        say(&sessions, &host, "child", "parent", "op-message", "bounded").await;

        let (_, counters) = Projector::with_persistence(&sessions, &sessions)
            .prepare_with_limits(&host, &session("parent"), limits)
            .await;
        assert!(counters.discovery_session_ids <= limits.relationship_scan.get());
        assert!(counters.discovery_control_reads <= limits.relationship_scan.get());
        assert!(counters.discovery_owned_ids <= limits.relationship_scan.get() * 2);
    });
}

#[test]
fn a_child_past_the_walks_budget_is_reached_by_the_turn_after_it() {
    let harness = Harness::new();
    let limits = bounded_limits(8, 8);
    let child_count = limits.relationship_scan.get() + 1;
    let children = numbered("child", child_count);
    let mut all = names(&["parent"]);
    all.extend(children.iter().cloned());
    let world = World::holding(&all);
    block_on(async {
        let host = harness.host();
        let parent = session("parent");
        {
            let sessions = world.store().await;
            for child_id in &children {
                adopt(&sessions, &host, "parent", child_id).await;
            }
            say(
                &sessions,
                &host,
                &children[child_count - 1],
                "parent",
                "late-message",
                "late bounded delivery",
            )
            .await;
        }

        for turn in 0..2 {
            let restarted = world.store().await;
            let (prepared, counters) = Projector::with_persistence(&restarted, &restarted)
                .prepare_with_limits(&host, &parent, limits)
                .await;
            assert!(counters.discovery_session_ids <= limits.relationship_scan.get());
            assert!(counters.discovery_control_reads <= limits.relationship_scan.get());
            if turn == 0 {
                assert!(prepared.is_none());
            } else {
                assert!(
                    prepared
                        .expect("the turn that reaches the last child")
                        .content
                        .contains("late bounded delivery")
                );
            }
        }
    });
}

#[test]
fn a_child_with_a_backlog_does_not_hold_the_walk_at_the_first_page_forever() {
    let harness = Harness::new();
    let limits = bounded_limits(8, 8);
    let child_count = limits.turn.get() + 1;
    let children = numbered("child", child_count);
    let mut all = names(&["parent"]);
    all.extend(children.iter().cloned());
    let world = World::holding(&all);
    block_on(async {
        let host = harness.host();
        let parent = session("parent");
        {
            let sessions = world.store().await;
            for child_id in &children {
                adopt(&sessions, &host, "parent", child_id).await;
            }
            for index in 0..4 {
                say(
                    &sessions,
                    &host,
                    "child-000",
                    "parent",
                    &format!("early-operation-{index:02}"),
                    &format!("early-backlog-{index:02}"),
                )
                .await;
            }
            say(
                &sessions,
                &host,
                "child-008",
                "parent",
                "late-operation",
                "late-page-delivery",
            )
            .await;
        }

        let page_limit = limits.turn.get().min(limits.relationship_scan.get());
        let rotation_bound = child_count.div_ceil(page_limit);
        let mut late_seen = false;
        for turn in 0..rotation_bound {
            {
                let restarted = world.store().await;
                let owner = session("child-000");
                let consumer = consumer_id();
                let early = communication_manager::Manager::new(&restarted)
                    .prepare_parent_boundary_page(
                        &host,
                        route(&owner, &consumer, &parent),
                        ParentDeliveryState::TurnBoundary,
                        None,
                        DeliveryPageLimit::new(1).expect("a page limit"),
                    )
                    .await
                    .expect("a boundary page");
                assert!(early.has_more, "the backlogged child still has a backlog");
            }
            let prepared = {
                let restarted = world.store().await;
                Projector::with_persistence(&restarted, &restarted)
                    .prepare_with_limits(&host, &parent, limits)
                    .await
                    .0
                    .expect("a prepared turn")
            };
            assert!(prepared.content.contains("<subagent_deliveries"));

            let replay = {
                let restarted = world.store().await;
                Projector::with_persistence(&restarted, &restarted)
                    .prepare_with_limits(&host, &parent, limits)
                    .await
                    .0
                    .expect("the same turn again")
            };
            assert_eq!(replay, prepared);
            late_seen = late_seen || replay.content.contains("late-page-delivery");

            {
                let restarted = world.store().await;
                let projector = Projector::with_persistence(&restarted, &restarted);
                let index = RelationshipIndex::new(&restarted, &parent);
                if turn == 0 {
                    assert_eq!(prepared.acknowledgements.len(), 1);
                    let mut partial = prepared.acknowledgements[0].clone();
                    partial.discovery = None;
                    projector.acknowledge(&host, &[partial]).await;
                    let retained = index
                        .delivery_page(limits.turn, limits.relationship_scan)
                        .await
                        .expect("a walk over the slots");
                    assert_eq!(
                        retained.start_offset, 0,
                        "a turn that does not say where the walk got to does not move it"
                    );
                }
                projector.acknowledge(&host, &replay.acknowledgements).await;
                if turn == 0 {
                    let next = index
                        .delivery_page(limits.turn, limits.relationship_scan)
                        .await
                        .expect("a walk over the slots");
                    assert_ne!(next.start_offset, 0);
                }
            }
            if late_seen {
                break;
            }
        }
        assert!(late_seen);

        let restarted = world.store().await;
        let deferred = Projector::with_persistence(&restarted, &restarted)
            .prepare_with_limits(&host, &parent, limits)
            .await
            .0
            .expect("the turn the walk comes round to");
        assert!(!deferred.acknowledgements.is_empty());
        assert_eq!(deferred.acknowledgements[0].child_id.as_str(), "child-000");
        assert!(
            deferred.acknowledgements[0]
                .delivery
                .delivery_id
                .as_str()
                .starts_with("early-operation-")
        );
    });
}

#[test]
fn a_child_an_older_trogonai_never_indexed_is_found_by_the_migration_pass() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "legacy-child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        world.index(&names(&["legacy-child"]));
        adopt(&sessions, &host, "parent", "legacy-child").await;
        assert!(
            RelationshipIndex::new(&sessions, &parent)
                .remove_child(&child("legacy-child"), &host)
                .await
                .expect("an index the edge could be taken out of")
        );
        say(
            &sessions,
            &host,
            "legacy-child",
            "parent",
            "legacy-message",
            "legacy edge recovered",
        )
        .await;

        let (prepared, counters) = Projector::with_persistence(&sessions, &sessions)
            .prepare_counted(&host, &parent)
            .await;
        let prepared = prepared.expect("a prepared turn");
        assert!(prepared.content.contains("legacy edge recovered"));
        assert!(counters.discovery_session_ids <= MAX_CANDIDATE_READS);
        assert!(counters.discovery_control_reads <= MAX_CANDIDATE_READS);
    });
}

/// The control branch a session grows once it has children, and the index in it.
const CONTROL_DIR: &str = "subagent";

#[test]
fn preparing_a_turn_of_a_session_with_no_children_creates_no_control_branch() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent"]));
    world.index(&names(&["parent"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");

        let prepared = Projector::with_persistence(&sessions, &sessions)
            .prepare(&host, &parent)
            .await;

        assert!(prepared.is_none(), "a session with no children has nothing to deliver");
        let parent_dir = world.sessions.dir("parent").expect("the parent's directory");
        assert!(
            !parent_dir.names().iter().any(|name| name == CONTROL_DIR),
            "no child exists, so no relationship index is made before the first provider request: {:?}",
            parent_dir.names()
        );
    });
}

#[test]
fn the_control_branch_appears_when_the_first_child_does() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        Projector::with_persistence(&sessions, &sessions)
            .prepare(&host, &parent)
            .await;
        let parent_dir = world.sessions.dir("parent").expect("the parent's directory");
        assert!(!parent_dir.names().iter().any(|name| name == CONTROL_DIR));

        adopt(&sessions, &host, "parent", "child").await;

        assert!(
            parent_dir.names().iter().any(|name| name == CONTROL_DIR),
            "adopting a child makes the branch the index lives in"
        );
    });
}

#[test]
fn a_legacy_edge_beyond_the_first_pages_is_still_found_across_restarts() {
    let harness = Harness::new();
    let ordinary = numbered("ordinary", 64);
    let mut all = names(&["migration-parent", "legacy-child"]);
    all.extend(ordinary.iter().cloned());
    let world = World::holding(&all);
    let mut listed = names(&["legacy-child"]);
    listed.extend(ordinary.iter().cloned());
    world.index(&listed);
    block_on(async {
        let host = harness.host();
        let parent = session("migration-parent");
        {
            let sessions = world.store().await;
            adopt(&sessions, &host, "migration-parent", "legacy-child").await;
            assert!(
                RelationshipIndex::new(&sessions, &parent)
                    .remove_child(&child("legacy-child"), &host)
                    .await
                    .expect("an index the edge could be taken out of")
            );
            say(
                &sessions,
                &host,
                "legacy-child",
                "migration-parent",
                "legacy-late-message",
                "legacy child beyond stable pages",
            )
            .await;
        }

        let mut discovered = false;
        for _ in 0..8 {
            let restarted = world.store().await;
            if let Some(prepared) = Projector::with_persistence(&restarted, &restarted)
                .prepare(&host, &parent)
                .await
            {
                discovered = prepared.content.contains("legacy child beyond stable pages");
            }
            if discovered {
                break;
            }
            listed.retain(|name| name != "migration-parent");
            listed.insert(0, "migration-parent".to_owned());
            world.index(&listed);
        }
        assert!(discovered);
    });
}

#[test]
fn a_child_that_has_been_detached_is_neither_read_nor_acknowledged() {
    let harness = Harness::new();
    let world = World::holding(&names(&["parent", "child"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        let parent = session("parent");
        adopt(&sessions, &host, "parent", "child").await;
        say(&sessions, &host, "child", "parent", "op-message", "private payload").await;

        store_control(&sessions, &child_record("child", None)).await;

        assert!(
            Projector::with_persistence(&sessions, &sessions)
                .prepare(&host, &parent)
                .await
                .is_none(),
            "a child that is nobody's child has nothing to say to this parent"
        );
        assert!(human_page(&sessions, &host, "child", "parent", 10).await.is_err());
    });
}

#[test]
fn a_grandchild_reports_to_its_own_parent_rather_than_to_the_root() {
    let harness = Harness::new();
    let world = World::holding(&names(&["root", "child", "grandchild"]));
    block_on(async {
        let sessions = world.store().await;
        let host = harness.host();
        adopt(&sessions, &host, "root", "child").await;
        adopt(&sessions, &host, "child", "grandchild").await;
        say(
            &sessions,
            &host,
            "grandchild",
            "child",
            "op-grandchild-message",
            "grandchild report",
        )
        .await;

        let prepared = Projector::with_persistence(&sessions, &sessions)
            .prepare(&host, &session("child"))
            .await
            .expect("a prepared turn for the middle session");
        assert!(prepared.content.contains("grandchild report"));
        assert_eq!(prepared.acknowledgements.len(), 1);
        assert_eq!(prepared.acknowledgements[0].child_id.as_str(), "grandchild");
        assert_eq!(prepared.acknowledgements[0].target_session_id.as_str(), "child");
    });
}
