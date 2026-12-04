use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, SessionSummary, WorkspaceRoot};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::configuration::Configuration;
use crate::control_store::Record;
use crate::lifecycle::{Mode, State as ChildState};
use crate::name::SubagentName;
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

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn child(raw: &str) -> SubagentId {
    SubagentId::new(raw).expect("a child id")
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

/// A store over a fresh home holding a session per name in `names`.
///
/// The sessions are listed in the index as well as written, because a
/// migration walks a snapshot of the index rather than the directory.
fn store_holding(names: &[&str]) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let mut rows = Vec::new();
    for name in names {
        sessions
            .put_dir(name, FileMode::PRIVATE_DIR)
            .put_file(MANIFEST_FILE, snapshot(name), FileMode::PRIVATE_FILE);
        let mut row = SessionSummary::new(session(name), UnixMillis::new(100), UnixMillis::new(100), 1);
        row.workspace_root = Some(workspace());
        rows.push(row);
    }
    sessions.put_file(
        INDEX_FILE,
        SessionIndex::new(rows).encode().into_bytes(),
        FileMode::PRIVATE_FILE,
    );
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn scan() -> ScanLimit {
    ScanLimit::MAX
}

fn limit(of: usize) -> PageLimit {
    PageLimit::new(of).expect("a page limit")
}

fn names(page: &CandidatePage) -> Vec<&str> {
    page.candidates
        .iter()
        .map(|candidate| candidate.child_id.as_str())
        .collect()
}

fn child_record(child_id: &str, parent_id: &str) -> Record {
    Record {
        child_id: session(child_id),
        generation: 0,
        parent_id: Some(session(parent_id)),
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
        state: ChildState::Idle,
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

#[test]
fn a_pointer_file_reads_back_as_what_was_written() {
    let bytes = encode_lookup(&child("c1"), 3, NO_SLOT, 7);

    let lookup = decode_lookup(&bytes).expect("a pointer file");

    assert_eq!(
        lookup,
        Lookup {
            storage_epoch: 7,
            slot: 3,
            prior_free_next: NO_SLOT,
            child_id: child("c1"),
        }
    );
}

#[test]
fn bytes_that_are_not_a_pointer_file_are_refused() {
    let bytes = encode_lookup(&child("c1"), 3, NO_SLOT, 7);

    assert_eq!(
        decode_lookup(&bytes[..bytes.len() - 1]),
        Err(IndexError::InvalidIndex),
        "a pointer file that stops short of the child it names is not one"
    );
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(
        decode_lookup(&trailing),
        Err(IndexError::InvalidIndex),
        "bytes past the child are bytes trogonai did not write"
    );
    let mut wrong_magic = bytes.clone();
    wrong_magic[0] = b'X';
    assert_eq!(decode_lookup(&wrong_magic), Err(IndexError::InvalidIndex));
    assert_eq!(decode_lookup(&[]), Err(IndexError::InvalidIndex));
}

#[test]
fn a_pointer_file_from_before_storage_epochs_reads_into_the_first_one() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(LOOKUP_MAGIC);
    bytes.extend_from_slice(&LEGACY_LOOKUP_SCHEMA_VERSION.to_le_bytes());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
    bytes.extend_from_slice(&5u16.to_le_bytes());
    bytes.extend_from_slice(b"child");

    let lookup = decode_lookup(&bytes).expect("a pointer file an older trogonai wrote");

    assert_eq!(lookup.storage_epoch, 0);
    assert_eq!(lookup.slot, 3);
    assert_eq!(lookup.child_id.as_str(), "child");
}

#[test]
fn a_budget_of_no_slots_is_not_a_budget() {
    assert_eq!(ScanLimit::new(0), Err(ValidationError::InvalidCursor));
    assert_eq!(
        ScanLimit::new(MAX_CANDIDATE_READS + 1),
        Err(ValidationError::InvalidCursor)
    );
    assert_eq!(
        ScanLimit::new(MAX_CANDIDATE_READS).expect("the whole budget"),
        ScanLimit::MAX
    );
    assert_eq!(ScanLimit::MAX.get(), MAX_CANDIDATE_READS);
}

#[test]
fn a_child_is_given_a_slot_once_and_keeps_it() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);

    let first = block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot for a first child");
    let again = block_on(index.ensure_child(&child("c1"), &harness.host())).expect("the slot the child already had");

    assert!(first.changed, "a child nobody had indexed is a change");
    assert_eq!(first.slot, 0);
    assert!(!again.changed, "the same child twice is one child");
    assert_eq!(again.slot, first.slot);
    assert_eq!(
        again.generation, first.generation,
        "finding a child where it already was retires nobody's cursor"
    );
}

#[test]
fn a_slot_given_back_is_the_next_one_handed_out() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    let first = block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let second = block_on(index.ensure_child(&child("c2"), &harness.host())).expect("a slot");

    let removed = block_on(index.remove_child(&child("c1"), &harness.host())).expect("the slot back");
    let third = block_on(index.ensure_child(&child("c3"), &harness.host())).expect("a slot");

    assert!(removed);
    assert_eq!(second.slot, 1);
    assert_eq!(
        third.slot, first.slot,
        "the free list hands back the slot that was given up"
    );
    let page = block_on(index.page(None, limit(10), scan())).expect("a walk over the slots");
    assert_eq!(names(&page), vec!["c3", "c2"]);
    assert_eq!(page.high_watermark, 2, "reusing a slot raises no watermark");
}

#[test]
fn giving_back_a_slot_a_parent_never_had_is_not_a_refusal() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);

    let removed = block_on(index.remove_child(&child("nobody"), &harness.host())).expect("nothing to give back");

    assert!(!removed);
}

#[test]
fn a_walk_carries_on_from_where_the_last_one_stopped() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    for name in ["c1", "c2", "c3"] {
        block_on(index.ensure_child(&child(name), &harness.host())).expect("a slot");
    }

    let first = block_on(index.page(None, limit(2), scan())).expect("a walk over the slots");
    let rest = block_on(index.page(
        Some(Cursor {
            generation: first.generation,
            offset: first.next_offset,
        }),
        limit(2),
        scan(),
    ))
    .expect("the rest of the walk");

    assert_eq!(names(&first), vec!["c1", "c2"]);
    assert!(first.has_more);
    assert_eq!(names(&rest), vec!["c3"]);
    assert!(!rest.has_more);
    assert_eq!(rest.next_offset, 3);
}

#[test]
fn a_cursor_from_another_run_of_the_index_is_refused() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let state = block_on(index.state()).expect("what the index says about itself");

    block_on(index.bump_generation(&harness.host())).expect("a fresh run of the index");

    let stale = block_on(index.page(
        Some(Cursor {
            generation: state.generation,
            offset: 0,
        }),
        limit(10),
        scan(),
    ));
    assert_eq!(stale, Err(IndexError::StaleCursor));
    let past_the_end = block_on(index.page(
        Some(Cursor {
            generation: state.generation + 1,
            offset: 99,
        }),
        limit(10),
        scan(),
    ));
    assert_eq!(past_the_end, Err(IndexError::InvalidCursor));
}

#[test]
fn one_slot_can_be_read_without_walking_the_rest() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let second = block_on(index.ensure_child(&child("c2"), &harness.host())).expect("a slot");
    block_on(index.remove_child(&child("c2"), &harness.host())).expect("the slot back");
    let state = block_on(index.state()).expect("what the index says about itself");

    let held = block_on(index.candidate_at(state.generation, 0)).expect("what slot zero holds");
    let freed = block_on(index.candidate_at(state.generation, second.slot)).expect("what a freed slot holds");

    assert_eq!(
        held,
        Some(Candidate {
            child_id: child("c1"),
            slot: 0,
        })
    );
    assert_eq!(freed, None);
    assert_eq!(
        block_on(index.candidate_at(state.generation, state.high_watermark)),
        Err(IndexError::InvalidCursor)
    );
    assert_eq!(
        block_on(index.candidate_at(state.generation + 9, 0)),
        Err(IndexError::StaleCursor)
    );
}

#[test]
fn a_child_is_found_by_name_without_a_walk() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let second = block_on(index.ensure_child(&child("c2"), &harness.host())).expect("a slot");

    let found = block_on(index.lookup_slot(&child("c2"))).expect("where the child sits");
    block_on(index.remove_child(&child("c2"), &harness.host())).expect("the slot back");
    let gone = block_on(index.lookup_slot(&child("c2"))).expect("a child that is not indexed");

    assert_eq!(
        found,
        Some(LookupResult {
            generation: second.generation,
            slot: second.slot,
        })
    );
    assert_eq!(gone, None);
    assert_eq!(block_on(index.lookup_slot(&child("never-a-child"))), Ok(None));
}

#[test]
fn delivery_carries_on_from_where_it_left_off_and_comes_back_around() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    for name in ["c1", "c2"] {
        block_on(index.ensure_child(&child(name), &harness.host())).expect("a slot");
    }

    let first = block_on(index.delivery_page(limit(1), scan())).expect("a delivery pass");
    block_on(index.advance_delivery(first.start_offset, first.next_offset, &harness.host()))
        .expect("where delivery got to");
    let second = block_on(index.delivery_page(limit(1), scan())).expect("a delivery pass");
    block_on(index.advance_delivery(second.start_offset, second.next_offset, &harness.host()))
        .expect("where delivery got to");
    let third = block_on(index.delivery_page(limit(1), scan())).expect("a delivery pass");

    assert_eq!(names(&first), vec!["c1"]);
    assert_eq!(names(&second), vec!["c2"]);
    assert_eq!(
        names(&third),
        vec!["c1"],
        "a pass past the last slot starts over rather than starving the first"
    );
}

#[test]
fn a_delivery_pass_with_room_left_over_reads_on_from_the_start() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    for name in ["c1", "c2"] {
        block_on(index.ensure_child(&child(name), &harness.host())).expect("a slot");
    }
    block_on(index.advance_delivery(0, 1, &harness.host())).expect("where delivery got to");

    let page = block_on(index.delivery_page(limit(10), scan())).expect("a delivery pass");

    assert_eq!(page.start_offset, 1);
    assert_eq!(
        names(&page),
        vec!["c2", "c1", "c2"],
        "the ring comes back around within one pass, and the budget is what stops it"
    );
    assert!(!page.has_more);
}

#[test]
fn delivery_that_has_already_moved_on_is_not_rewound() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    for name in ["c1", "c2"] {
        block_on(index.ensure_child(&child(name), &harness.host())).expect("a slot");
    }
    block_on(index.advance_delivery(0, 1, &harness.host())).expect("where delivery got to");

    block_on(index.advance_delivery(0, 0, &harness.host())).expect("a pass that started where delivery no longer is");

    let page = block_on(index.delivery_page(limit(1), scan())).expect("a delivery pass");
    assert_eq!(names(&page), vec!["c2"]);
}

#[test]
fn a_name_no_session_answers_to_has_no_index() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let nobody = session("nobody");
    let index = RelationshipIndex::new(&store, &nobody);

    assert_eq!(
        block_on(index.ensure_child(&child("c1"), &harness.host())),
        Err(IndexError::SessionNotFound)
    );
    assert_eq!(block_on(index.state()), Err(IndexError::SessionNotFound));
}

#[test]
fn an_index_with_an_edit_in_flight_answers_nobody_until_it_is_finished() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");

    {
        let mut opened = block_on(index.open_writable()).expect("a hold on the index");
        let mut header = block_on(opened.load_header()).expect("the header");
        header.pending = Some(Pending {
            kind: PendingKind::Allocate,
            slot: header.high_watermark,
            next_free: NO_SLOT,
            child: child("c2"),
        });
        block_on(opened.save_header(&header)).expect("an edit written down");
    }

    assert_eq!(
        block_on(index.state()),
        Err(IndexError::CommitIndeterminate),
        "a reader may not answer from an index in the middle of an edit"
    );

    block_on(index.recover_for_query(&harness.host())).expect("the edit finished");

    let page = block_on(index.page(None, limit(10), scan())).expect("a walk over the slots");
    assert_eq!(
        names(&page),
        vec!["c1", "c2"],
        "whoever opens the index next finishes what the last writer started"
    );
}

#[test]
fn an_edit_that_will_not_replay_starts_the_slots_over() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let before = block_on(index.state()).expect("what the index says about itself");

    {
        let mut opened = block_on(index.open_writable()).expect("a hold on the index");
        let mut header = block_on(opened.load_header()).expect("the header");
        header.pending = Some(Pending {
            kind: PendingKind::Allocate,
            slot: 99,
            next_free: NO_SLOT,
            child: child("c2"),
        });
        block_on(opened.save_header(&header)).expect("an edit written down");
    }

    block_on(index.repair_for_query(&harness.host())).expect("an index somebody may read");

    let after = block_on(index.state()).expect("what the index says about itself");
    assert_eq!(after.high_watermark, 0, "the slots start over");
    assert_ne!(
        after.generation, before.generation,
        "a repair retires every cursor anybody held"
    );
    assert_eq!(
        block_on(index.lookup_slot(&child("c1"))),
        Ok(None),
        "a pointer file from the previous epoch is not this epoch's"
    );
    assert!(
        block_on(index.ensure_child(&child("c1"), &harness.host()))
            .expect("a slot in the new epoch")
            .changed,
        "a child indexed in the previous epoch is not indexed in this one"
    );
}

#[test]
fn a_repair_that_somebody_else_already_did_does_nothing() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let before = block_on(index.state()).expect("what the index says about itself");

    block_on(index.repair_for_query(&harness.host())).expect("nothing to repair");

    let after = block_on(index.state()).expect("what the index says about itself");
    assert_ne!(after.generation, before.generation);
    assert_eq!(after.high_watermark, 0);
}

#[test]
fn nothing_is_finished_when_no_edit_was_started() {
    let store = store_holding(&["p1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.ensure_child(&child("c1"), &harness.host())).expect("a slot");
    let before = block_on(index.state()).expect("what the index says about itself");

    block_on(index.recover_for_query(&harness.host())).expect("nothing to finish");

    assert_eq!(
        block_on(index.state()).expect("what the index says about itself"),
        before
    );
}

#[test]
fn a_migration_indexes_the_children_an_older_trogonai_never_did() {
    let store = store_holding(&["p1", "c1", "c2", "stranger"]);
    let harness = Harness::new();
    let parent = session("p1");
    for (name, whose) in [("c1", "p1"), ("c2", "p1"), ("stranger", "somebody-else")] {
        let mut capability =
            block_on(store.open_subagent_control_writable(&session(name))).expect("a hold on the child's branch");
        block_on(control_store::Store::new(&mut capability, session(name)).save(&child_record(name, whose)))
            .expect("a filed record");
    }
    let index = RelationshipIndex::new(&store, &parent);

    let stats = block_on(index.migrate_legacy_page(&harness.host())).expect("one pass");

    assert_eq!(stats.candidate_reads, 4, "every session is looked at once");
    assert_eq!(
        stats.indexed_edges, 2,
        "only the sessions that say this parent are indexed"
    );
    let page = block_on(index.page(None, limit(10), scan())).expect("a walk over the slots");
    let mut found = names(&page);
    found.sort_unstable();
    assert_eq!(found, vec!["c1", "c2"]);
}

#[test]
fn a_migration_that_has_already_been_run_indexes_nothing_twice() {
    let store = store_holding(&["p1", "c1"]);
    let harness = Harness::new();
    let parent = session("p1");
    let mut capability =
        block_on(store.open_subagent_control_writable(&session("c1"))).expect("a hold on the child's branch");
    block_on(control_store::Store::new(&mut capability, session("c1")).save(&child_record("c1", "p1")))
        .expect("a filed record");
    let index = RelationshipIndex::new(&store, &parent);
    block_on(index.migrate_legacy_page(&harness.host())).expect("one pass");

    let again = block_on(index.migrate_legacy_page(&harness.host())).expect("another pass");

    assert_eq!(
        again.indexed_edges, 0,
        "a second pass over what was already indexed changes nothing"
    );
}

#[test]
fn every_refusal_names_itself() {
    for refusal in [
        IndexError::SessionNotFound,
        IndexError::InvalidCursor,
        IndexError::StaleCursor,
        IndexError::LockBusy,
        IndexError::LockUnsupported,
        IndexError::Cancelled,
        IndexError::InvalidIndex,
        IndexError::PathUnsafe,
        IndexError::CommitIndeterminate,
        IndexError::RecoveryRequired,
        IndexError::StoreUnavailable,
        IndexError::GenerationExhausted,
        IndexError::SlotExhausted,
    ] {
        assert!(!refusal.to_string().is_empty());
    }
}

#[test]
fn what_the_branch_refuses_is_read_as_what_the_index_could_not_do() {
    assert_eq!(map_child(ChildStoreError::LockBusy), IndexError::LockBusy);
    assert_eq!(map_child(ChildStoreError::LockUnsupported), IndexError::LockUnsupported);
    assert_eq!(map_child(ChildStoreError::LockCancelled), IndexError::Cancelled);
    assert_eq!(map_child(ChildStoreError::PathUnsafe), IndexError::PathUnsafe);
    assert_eq!(
        map_child(ChildStoreError::PermissionsUnsupported),
        IndexError::PathUnsafe
    );
    assert_eq!(
        map_child(ChildStoreError::CommitIndeterminate),
        IndexError::CommitIndeterminate
    );
    assert_eq!(map_child(ChildStoreError::ReadOnly), IndexError::StoreUnavailable);
    assert_eq!(
        map_open(SubagentControlError::Open(SessionOpenError::NotFound)),
        IndexError::SessionNotFound
    );
    assert_eq!(
        map_open(SubagentControlError::Open(SessionOpenError::PathUnsafe)),
        IndexError::PathUnsafe
    );
    assert_eq!(
        map_open(SubagentControlError::StoreUnavailable),
        IndexError::StoreUnavailable
    );
}
