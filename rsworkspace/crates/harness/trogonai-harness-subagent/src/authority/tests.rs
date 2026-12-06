use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_permissions::{
    ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, RuleIdentity, RuleKey, RuleKind, SessionGrant, SetRule,
};
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, SessionSummary, WorkspaceRoot};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::communication::{AdmissionGrants, Ledger};
use crate::configuration::Configuration;
use crate::control_store::Record;
use crate::lifecycle::{Mode, State as ChildState};
use crate::name::SubagentName;
use crate::notification::{NotificationPolicy, NotificationPolicyInput};

use super::*;

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a tool name")
}

fn key(canonical: &str) -> RuleKey {
    RuleKey::new(
        RuleKind::Command,
        RuleIdentity::new(canonical).expect("a rule identity"),
    )
}

fn confirming(key: &RuleKey, shown: &str, decision: ConfirmedDecision) -> ConfirmedRuleEvent {
    ConfirmedRuleEvent::Set(SetRule {
        key: key.clone(),
        display_identity: DisplayIdentity::new(shown).expect("a display identity"),
        decision,
        expected_generation: None,
    })
}

fn grants(pairs: &[(&str, &str)]) -> SessionGrants {
    let mut grants = SessionGrants::new();
    for (permission, pattern) in pairs {
        grants.allow(SessionGrant::new(*permission, *pattern));
    }
    grants
}

fn host_input(permission_state: SessionPermissions) -> HostAuthorityInput {
    HostAuthorityInput {
        tools: vec![tool("run_command")],
        integrations: Vec::new(),
        rules: PermissionRuleSet::new(Vec::new()),
        grants: SessionGrants::new(),
        permission_state,
        mcp_view: None,
    }
}

#[test]
fn child_permission_admission_inherits_and_never_elevates() {
    let cases = [
        (PermissionMode::Ask, None, Some(PermissionMode::Ask)),
        (PermissionMode::Auto, None, Some(PermissionMode::Auto)),
        (PermissionMode::Yolo, None, Some(PermissionMode::Yolo)),
        (
            PermissionMode::Ask,
            Some(PermissionMode::Ask),
            Some(PermissionMode::Ask),
        ),
        (PermissionMode::Ask, Some(PermissionMode::Auto), None),
        (PermissionMode::Ask, Some(PermissionMode::Yolo), None),
        (
            PermissionMode::Auto,
            Some(PermissionMode::Ask),
            Some(PermissionMode::Ask),
        ),
        (
            PermissionMode::Auto,
            Some(PermissionMode::Auto),
            Some(PermissionMode::Auto),
        ),
        (PermissionMode::Auto, Some(PermissionMode::Yolo), None),
        (
            PermissionMode::Yolo,
            Some(PermissionMode::Ask),
            Some(PermissionMode::Ask),
        ),
        (
            PermissionMode::Yolo,
            Some(PermissionMode::Auto),
            Some(PermissionMode::Auto),
        ),
        (
            PermissionMode::Yolo,
            Some(PermissionMode::Yolo),
            Some(PermissionMode::Yolo),
        ),
    ];
    for (parent, requested, expected) in cases {
        let admitted = admit_child_permission(parent, requested);
        match expected {
            Some(mode) => assert_eq!(admitted, Ok(mode), "{parent:?} asked for {requested:?}"),
            None => assert_eq!(
                admitted,
                Err(PermissionAdmissionError::PermissionEscalation),
                "{parent:?} asked for {requested:?}"
            ),
        }
    }
}

#[test]
fn host_authority_preserves_session_denies_and_filters_undelegated_allows() {
    let allow_key = key("command\0git status");
    let allow_state = SessionPermissions::new()
        .apply(&confirming(&allow_key, "git status", ConfirmedDecision::Allow))
        .applied()
        .expect("the allow to land");

    let deny_key = key("command\0rm -rf build");
    let parent_state = allow_state
        .apply(&confirming(&deny_key, "rm -rf build", ConfirmedDecision::Deny))
        .applied()
        .expect("the deny to land");

    let host = HostAuthority::capture(host_input(parent_state));

    assert_eq!(host.permission_state().rules().len(), 1);
    assert_eq!(host.permission_state().rules()[0].decision(), ConfirmedDecision::Deny);
    assert_eq!(host.permission_state().rules()[0].key(), &deny_key);
    assert_eq!(host.permission_state().decide(&allow_key), None);
    assert_eq!(host.permission_state().decide(&deny_key), Some(ConfirmedDecision::Deny));
}

#[test]
fn a_capture_that_lost_an_allow_is_a_different_generation() {
    let allow_key = key("command\0git status");
    let with_allow = SessionPermissions::new()
        .apply(&confirming(&allow_key, "git status", ConfirmedDecision::Allow))
        .applied()
        .expect("the allow to land");

    let projected = HostAuthority::capture(host_input(with_allow));
    let empty = HostAuthority::capture(host_input(SessionPermissions::new()));

    assert_ne!(projected.generation(), empty.generation());
}

#[test]
fn merged_grants_keep_the_host_first_and_add_only_what_is_new() {
    let host = grants(&[("read", "src/**"), ("bash", "zig build*")]);
    let durable = grants(&[("read", "src/**"), ("sandbox", "zig build*")]);

    let merged = merge_grants(&host, &durable);

    let permissions: Vec<&str> = merged.grants().iter().map(|grant| grant.permission.as_str()).collect();
    assert_eq!(permissions, ["read", "bash", "sandbox"]);
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

/// What a session the runtime wrote and nobody has touched since looks like.
fn snapshot(id: &str) -> Vec<u8> {
    format!(
            r#"{{"schema_version":2,"id":"{id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":0,"total_output_tokens":0}}"#
        )
        .into_bytes()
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

/// A store over a fresh home holding a session per name in `names`.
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

fn control_record(child: &str, parent: Option<&str>, mode: PermissionMode) -> Record {
    Record {
        child_id: session(child),
        generation: 0,
        parent_id: parent.map(session),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("research").expect("a subagent name"),
            model: None,
            effort: None,
            permission_mode: mode,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: ChildAccess::Full,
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

fn attach(store: &SessionStore, record: &Record) {
    let mut capability = block_on(store.open_subagent_control_writable(&record.child_id))
        .expect("a writable hold on the subagent branch");
    let mut control = control_store::Store::new(&mut capability, record.child_id.clone());
    block_on(control.save(record)).expect("a filed control record");
}

struct FixedHost(HostAuthority);

impl HostResolver for FixedHost {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(self.0.clone())
    }
}

struct NoHost;

impl HostResolver for NoHost {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Err(HostResolveError::Unavailable)
    }
}

fn host_holding() -> FixedHost {
    FixedHost(HostAuthority::capture(HostAuthorityInput {
        tools: vec![tool("run_command"), tool("subagent")],
        integrations: Vec::new(),
        rules: PermissionRuleSet::new(Vec::new()),
        grants: grants(&[("read", "src/**")]),
        permission_state: SessionPermissions::new(),
        mcp_view: None,
    }))
}

fn read_only_record(child: &str, parent: Option<&str>) -> Record {
    let mut record = control_record(child, parent, PermissionMode::Yolo);
    record.configuration.access = ChildAccess::ReadOnly;
    record
}

/// A host holding a tool that reads, one that writes, and an MCP tool.
fn host_vouching_for_reads() -> FixedHost {
    FixedHost(
        HostAuthority::capture(HostAuthorityInput {
            tools: vec![tool("read_file"), tool("write_file"), tool("subagent")],
            integrations: vec![tool("mcp__docs__search")],
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            permission_state: SessionPermissions::new(),
            mcp_view: None,
        })
        .reading_through(ReadOnlyTools::only([tool("read_file"), tool("grep")])),
    )
}

#[test]
fn a_read_only_child_resolves_to_only_the_tools_its_host_vouched_for() {
    let store = store_holding(&["child", "root"]);
    attach(&store, &read_only_record("child", Some("root")));
    let host = host_vouching_for_reads();
    let resolver = Resolver::with_persistence(NativeAuthorityPersistence::new(&store), &host);

    let snapshot = block_on(resolver.resolve(&session("child"))).expect("a resolution");

    assert_eq!(snapshot.access(), ChildAccess::ReadOnly);
    let view = snapshot.view();
    assert_eq!(
        view.tools,
        [tool("read_file")],
        "grep was vouched for but the root never held it"
    );
    assert!(view.integrations.is_empty(), "nothing vouches for an MCP tool");
    assert!(snapshot.mcp_view().is_none());
}

#[test]
fn a_full_child_resolves_exactly_as_before_access_could_be_chosen() {
    let store = store_holding(&["child", "root"]);
    attach(&store, &control_record("child", Some("root"), PermissionMode::Yolo));
    let host = host_vouching_for_reads();
    let resolver = Resolver::with_persistence(NativeAuthorityPersistence::new(&store), &host);

    let snapshot = block_on(resolver.resolve(&session("child"))).expect("a resolution");

    assert_eq!(snapshot.access(), ChildAccess::Full);
    assert_eq!(snapshot.view().tools, [tool("read_file"), tool("write_file")]);
    assert_eq!(snapshot.view().integrations, [tool("mcp__docs__search")]);
}

#[test]
fn a_child_under_a_read_only_child_is_read_only_too() {
    let store = store_holding(&["child", "middle", "root"]);
    attach(&store, &control_record("child", Some("middle"), PermissionMode::Yolo));
    attach(&store, &read_only_record("middle", Some("root")));
    let host = host_vouching_for_reads();
    let resolver = Resolver::with_persistence(NativeAuthorityPersistence::new(&store), &host);

    let snapshot = block_on(resolver.resolve(&session("child"))).expect("a resolution");

    assert_eq!(snapshot.access(), ChildAccess::ReadOnly);
    assert_eq!(snapshot.view().tools, [tool("read_file")]);
}

#[test]
fn a_read_only_child_under_a_host_that_vouches_for_nothing_is_offered_nothing() {
    let store = store_holding(&["child", "root"]);
    attach(&store, &read_only_record("child", Some("root")));
    let host = host_holding();
    let resolver = Resolver::with_persistence(NativeAuthorityPersistence::new(&store), &host);

    let snapshot = block_on(resolver.resolve(&session("child"))).expect("a resolution");

    assert!(snapshot.view().tools.is_empty());
}

#[test]
fn a_read_only_child_does_not_share_a_generation_with_a_full_one() {
    let child = SessionId::new("child").expect("a session id");
    let root = SessionId::new("root").expect("a session id");

    assert_ne!(
        authority_generation(&child, &root, &[7], 11, 13, ChildAccess::Full),
        authority_generation(&child, &root, &[7], 11, 13, ChildAccess::ReadOnly),
    );
}

#[test]
fn a_child_never_inherits_the_delegation_tool() {
    let filtered = clone_tools_without_subagent(vec![tool("run_command"), tool("subagent"), tool("read_file")]);
    assert_eq!(filtered, [tool("run_command"), tool("read_file")]);
}

#[test]
fn a_child_cannot_change_the_contract_its_parents_run_is_held_to() {
    let filtered = clone_tools_without_subagent(vec![tool("task_contract"), tool("read_file")]);
    assert_eq!(filtered, [tool("read_file")]);
}

#[test]
fn a_child_resolves_to_the_authority_of_the_root_it_hangs_off() {
    let store = store_holding(&["child", "middle", "root"]);
    attach(&store, &control_record("child", Some("middle"), PermissionMode::Ask));
    attach(&store, &control_record("middle", Some("root"), PermissionMode::Yolo));
    let host = host_holding();
    let resolver = Resolver::with_persistence(NativeAuthorityPersistence::new(&store), &host);

    let snapshot = block_on(resolver.resolve(&session("child"))).expect("a resolution");

    assert_eq!(snapshot.child_id(), &session("child"));
    assert_eq!(snapshot.root_id(), &session("root"));
    assert_ne!(snapshot.generation(), 0);
    let view = snapshot.view();
    assert_eq!(view.tools, [tool("run_command")]);
    assert!(
        !view.tools.iter().any(|tool| tool.as_str() == "subagent"),
        "delegation stays with the root"
    );
    assert_eq!(view.permission_mode, PermissionMode::Ask);
    assert_eq!(view.root_id, &session("root"));
}

fn write_durable_grants(store: &SessionStore, root: &SessionId, pairs: &[(&str, &str)]) {
    let mut ledger = Ledger::new(root.clone());
    let admitted = AdmissionGrants::new(
        pairs
            .iter()
            .map(|(permission, pattern)| SessionGrant::new(*permission, *pattern))
            .collect(),
    )
    .expect("grants a boundary will carry");
    ledger.apply_always_grants(&admitted).expect("the grants to land");
    let mut capability = block_on(store.open_subagent_control_writable(root)).expect("a writable hold");
    let mut durable = communication_store::Store::new(&mut capability, root.clone());
    block_on(durable.save(&ledger)).expect("a filed ledger");
}

#[test]
fn what_the_root_wrote_down_joins_what_the_host_holds() {
    let store = store_holding(&["child", "root"]);
    attach(&store, &control_record("child", Some("root"), PermissionMode::Ask));
    write_durable_grants(&store, &session("root"), &[("bash", "zig build*")]);
    let host = host_holding();
    let resolver = Resolver::new(&store, &host);

    let snapshot = block_on(resolver.resolve(&session("child"))).expect("a resolution");

    let permissions: Vec<&str> = snapshot
        .view()
        .grants
        .grants()
        .iter()
        .map(|grant| grant.permission.as_str())
        .collect();
    assert_eq!(permissions, ["read", "bash"]);
}

#[test]
fn a_grant_the_root_wrote_down_moves_the_generation() {
    let store = store_holding(&["child", "root"]);
    attach(&store, &control_record("child", Some("root"), PermissionMode::Ask));
    let host = host_holding();
    let before = block_on(Resolver::new(&store, &host).resolve(&session("child")))
        .expect("a resolution")
        .generation();

    write_durable_grants(&store, &session("root"), &[("bash", "zig build*")]);
    let after = block_on(Resolver::new(&store, &host).resolve(&session("child")))
        .expect("a resolution")
        .generation();

    assert_ne!(before, after);
}

#[test]
fn a_session_nobody_attached_a_child_to_is_refused() {
    let store = store_holding(&["child"]);
    let host = host_holding();
    let resolver = Resolver::new(&store, &host);

    assert_eq!(
        block_on(resolver.resolve(&session("child"))),
        Err(ResolveError::ChildNotAttached)
    );
}

#[test]
fn a_parent_chain_that_leads_back_on_itself_is_refused() {
    let store = store_holding(&["one", "two"]);
    attach(&store, &control_record("one", Some("two"), PermissionMode::Ask));
    attach(&store, &control_record("two", Some("one"), PermissionMode::Ask));
    let host = host_holding();
    let resolver = Resolver::new(&store, &host);

    assert_eq!(
        block_on(resolver.resolve(&session("one"))),
        Err(ResolveError::RelationshipCycle)
    );
}

#[test]
fn a_root_the_host_holds_nothing_for_is_refused() {
    let store = store_holding(&["child", "root"]);
    attach(&store, &control_record("child", Some("root"), PermissionMode::Ask));
    let resolver = Resolver::new(&store, &NoHost);

    assert_eq!(
        block_on(resolver.resolve(&session("child"))),
        Err(ResolveError::HostAuthorityUnavailable)
    );
}

#[test]
fn a_resolution_of_the_same_tree_is_the_same_generation() {
    let child = SessionId::new("child").expect("a session id");
    let root = SessionId::new("root").expect("a session id");

    let first = authority_generation(&child, &root, &[7, 3], 11, 13, ChildAccess::Full);
    let again = authority_generation(&child, &root, &[7, 3], 11, 13, ChildAccess::Full);
    let moved = authority_generation(&child, &root, &[8, 3], 11, 13, ChildAccess::Full);

    assert_eq!(first, again);
    assert_ne!(first, moved);
    assert_ne!(first, 0);
}

#[test]
fn host_authority_generation_distinguishes_literal_from_pattern_grants() {
    let mut literal = host_input(SessionPermissions::new());
    literal.grants.allow(SessionGrant::exact("read", "/w/scope*.txt"));
    let mut pattern = host_input(SessionPermissions::new());
    pattern.grants.allow(SessionGrant::new("read", "/w/scope*.txt"));
    let literal = HostAuthority::capture(literal);
    let pattern = HostAuthority::capture(pattern);
    assert_ne!(literal.generation(), pattern.generation());
}
