use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use futures_executor::block_on;
use trogonai_harness_session::runtime::SessionRuntime;

use super::*;

#[derive(Debug)]
struct StubProvider {
    id: String,
    gathered: String,
    applicable: String,
}

#[derive(Debug)]
struct AcknowledgingProvider {
    acknowledgments: AtomicUsize,
    fail: bool,
}

#[async_trait]
impl ContextProvider for AcknowledgingProvider {
    fn id(&self) -> &str {
        "acknowledging"
    }

    async fn gather_project_context(&self, input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some("initial rules".to_owned()),
            delivered_sources: vec!["AGENTS.md".to_owned()],
            evaluated_endpoints: vec!["/repo".to_owned()],
            notices: Vec::new(),
            delivery: Some(ContextDelivery::new(input.turn, 1)),
        }
    }

    async fn select_applicable_project_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some("later rules".to_owned()),
            delivered_sources: vec!["src/AGENTS.md".to_owned()],
            evaluated_endpoints: vec!["/repo/src".to_owned()],
            notices: Vec::new(),
            delivery: Some(ContextDelivery::new(input.turn, 2)),
        }
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        messages.push(Message::system(input.project_context.to_owned()));
    }

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}

    fn acknowledge_delivery(&self, _delivery: ContextDelivery) -> Result<(), ContextDeliveryError> {
        self.acknowledgments.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err(ContextDeliveryError::Conflict)
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl ContextProvider for StubProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some(self.gathered.clone()),
            delivered_sources: vec!["AGENTS.md".to_owned()],
            evaluated_endpoints: vec!["/repo".to_owned()],
            notices: vec!["one rule file was too long".to_owned()],
            delivery: None,
        }
    }

    async fn select_applicable_project_context(&self, _input: &LaterContextInput<'_>) -> ProviderContext {
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some(self.applicable.clone()),
            delivered_sources: vec!["src/AGENTS.md".to_owned()],
            evaluated_endpoints: vec!["/repo/src".to_owned()],
            notices: Vec::new(),
            delivery: None,
        }
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        messages.push(Message::system(input.project_context.to_owned()));
    }

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

#[derive(Debug)]
struct SilentProvider;

#[async_trait]
impl ContextProvider for SilentProvider {
    fn id(&self) -> &str {
        "silent"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some(String::new()),
            delivered_sources: Vec::new(),
            evaluated_endpoints: vec!["/repo".to_owned()],
            notices: Vec::new(),
            delivery: None,
        }
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

fn stub_registry() -> Registry {
    Registry::new(Arc::new(StubProvider {
        id: "builtin".to_owned(),
        gathered: "the project rules".to_owned(),
        applicable: "the rules for src".to_owned(),
    }))
}

fn initial_input<'input>(limits: &'input ContextLimits) -> InitialContextInput<'input> {
    InitialContextInput {
        turn: ContextTurnId::scoped("context-contract-test", 1),
        workspace_root: Path::new("/repo"),
        access_scope: None,
        targets: &[],
        omissions: &[],
        omission_summary: None,
        context_limits: limits,
        bounded_reconstruction: false,
    }
}

fn later_input<'input>(limits: &'input ContextLimits) -> LaterContextInput<'input> {
    LaterContextInput {
        prior_revisions: &[],
        delivered_revisions: &[],
        turn: ContextTurnId::scoped("context-contract-test", 1),
        workspace_root: Path::new("/repo"),
        access_scope: None,
        targets: &[],
        delivered_sources: &[],
        evaluated_endpoints: &[],
        context_limits: limits,
    }
}

#[test]
fn images_become_file_targets() {
    let images = vec![
        ImageAttachment {
            id: 1,
            path: "docs/diagram.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        },
        ImageAttachment {
            id: 2,
            path: "shot.jpg".to_owned(),
            media_type: "image/jpeg".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        },
    ];

    let targets = applicable_targets_for_images(&images);

    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].path, "docs/diagram.png");
    assert_eq!(targets[0].kind, TargetEntryKind::File);
    assert_eq!(targets[1].path, "shot.jpg");
}

#[test]
fn no_images_leave_no_targets() {
    assert!(applicable_targets_for_images(&[]).is_empty());
}

#[test]
fn nothing_omitted_summarizes_to_nothing() {
    let builder = ContextOmissionSummaryBuilder::new();

    assert!(builder.finish().is_none());
}

#[test]
fn omissions_are_counted_by_reason() {
    let mut builder = ContextOmissionSummaryBuilder::new();
    builder.add("a/AGENTS.md", OmissionReason::Oversized);
    builder.add("b/AGENTS.md", OmissionReason::Oversized);
    builder.add("c/AGENTS.md", OmissionReason::Symlink);

    let summary = builder.finish().expect("three things were left out");

    assert_eq!(summary.omitted_count, 3);
    assert_eq!(summary.reason_counts[OmissionReason::Oversized.index()], 2);
    assert_eq!(summary.reason_counts[OmissionReason::Symlink.index()], 1);
    assert_eq!(summary.reason_counts[OmissionReason::Unreadable.index()], 0);
}

#[test]
fn the_same_omissions_digest_the_same() {
    let mut left = ContextOmissionSummaryBuilder::new();
    let mut right = ContextOmissionSummaryBuilder::new();
    for builder in [&mut left, &mut right] {
        builder.add("a/AGENTS.md", OmissionReason::Unreadable);
        builder.add("b/AGENTS.md", OmissionReason::SelectionCap);
    }

    assert_eq!(
        left.finish().expect("two things were left out").digest,
        right.finish().expect("two things were left out").digest
    );
}

#[test]
fn a_different_reason_digests_differently() {
    let mut left = ContextOmissionSummaryBuilder::new();
    left.add("a/AGENTS.md", OmissionReason::Unreadable);
    let mut right = ContextOmissionSummaryBuilder::new();
    right.add("a/AGENTS.md", OmissionReason::Oversized);

    assert_ne!(
        left.finish().expect("one thing was left out").digest,
        right.finish().expect("one thing was left out").digest
    );
}

#[test]
fn sources_cannot_run_together_into_the_same_digest() {
    let mut left = ContextOmissionSummaryBuilder::new();
    left.add("ab", OmissionReason::Unreadable);
    left.add("c", OmissionReason::Unreadable);
    let mut right = ContextOmissionSummaryBuilder::new();
    right.add("a", OmissionReason::Unreadable);
    right.add("bc", OmissionReason::Unreadable);

    assert_ne!(
        left.finish().expect("two things were left out").digest,
        right.finish().expect("two things were left out").digest
    );
}

#[test]
fn merging_adds_the_counts_up() {
    let mut other = ContextOmissionSummaryBuilder::new();
    other.add("a/AGENTS.md", OmissionReason::Symlink);
    other.add("b/AGENTS.md", OmissionReason::Symlink);
    let merged_in = other.finish().expect("two things were left out");

    let mut builder = ContextOmissionSummaryBuilder::new();
    builder.add("c/AGENTS.md", OmissionReason::NonRegular);
    builder.merge(&merged_in);

    let summary = builder.finish().expect("three things were left out");
    assert_eq!(summary.omitted_count, 3);
    assert_eq!(summary.reason_counts[OmissionReason::Symlink.index()], 2);
    assert_eq!(summary.reason_counts[OmissionReason::NonRegular.index()], 1);
}

#[test]
fn merging_an_empty_summary_changes_nothing() {
    let mut builder = ContextOmissionSummaryBuilder::new();
    builder.add("a/AGENTS.md", OmissionReason::Unreadable);
    let before = builder.finish().expect("one thing was left out");

    builder.merge(&ContextOmissionSummary {
        omitted_count: 0,
        reason_counts: [0; OmissionReason::COUNT],
        digest: [7; 32],
    });

    assert_eq!(builder.finish().expect("still one thing"), before);
}

#[test]
fn every_reason_is_named_and_indexed_once() {
    let mut seen = [false; OmissionReason::COUNT];
    for reason in OmissionReason::ALL {
        assert!(!seen[reason.index()], "{} repeats", reason.label());
        seen[reason.index()] = true;
        assert!(!reason.label().is_empty());
    }
    assert!(seen.into_iter().all(|taken| taken));
}

#[test]
fn gathering_names_the_provider_it_came_from() {
    let limits = ContextLimits::default();
    let snapshot = block_on(stub_registry().gather_default_snapshot(&initial_input(&limits)));

    let contribution = snapshot.contribution.expect("the stub gathered something");
    assert_eq!(contribution.provider_id, "builtin");
    assert_eq!(contribution.content, "the project rules");
    assert_eq!(snapshot.delivered_sources, vec!["AGENTS.md".to_owned()]);
    assert_eq!(snapshot.notices.len(), 1);
}

#[test]
fn gathering_nothing_is_not_a_contribution_of_nothing() {
    let limits = ContextLimits::default();
    let registry = Registry::new(Arc::new(SilentProvider));

    let snapshot = block_on(registry.gather_default_snapshot(&initial_input(&limits)));

    assert!(snapshot.contribution.is_none());
    assert_eq!(snapshot.model_visible_text(), "");
    assert_eq!(snapshot.evaluated_endpoints, vec!["/repo".to_owned()]);
}

#[test]
fn a_provider_with_nothing_more_to_say_says_nothing() {
    let limits = ContextLimits::default();
    let registry = Registry::new(Arc::new(SilentProvider));

    let selected = block_on(registry.select_default_applicable_context(&later_input(&limits)));

    assert_eq!(selected, no_applicable_project_context());
    assert_eq!(selected.model_visible_text(), "");
}

#[test]
fn a_turn_starts_out_having_delivered_its_snapshot() {
    let limits = ContextLimits::default();
    let snapshot = block_on(stub_registry().gather_default_snapshot(&initial_input(&limits)));

    let state = DeliveryState::from_snapshot(&snapshot);

    assert_eq!(state.delivered_sources, vec!["AGENTS.md".to_owned()]);
    assert_eq!(state.evaluated_endpoints, vec!["/repo".to_owned()]);
}

#[test]
fn committing_takes_what_was_selected_out_of_the_selection() {
    let limits = ContextLimits::default();
    let registry = stub_registry();
    let snapshot = block_on(registry.gather_default_snapshot(&initial_input(&limits)));
    let mut state = DeliveryState::from_snapshot(&snapshot);
    let mut selected = block_on(registry.select_default_applicable_context(&later_input(&limits)));

    state.commit(&mut selected);

    assert_eq!(
        state.delivered_sources,
        vec!["AGENTS.md".to_owned(), "src/AGENTS.md".to_owned()]
    );
    assert_eq!(
        state.evaluated_endpoints,
        vec!["/repo".to_owned(), "/repo/src".to_owned()]
    );
    assert!(selected.delivered_sources.is_empty());
    assert!(selected.evaluated_endpoints.is_empty());
    assert_eq!(selected.model_visible_text(), "the rules for src");
}

#[test]
fn committing_twice_does_not_deliver_twice() {
    let limits = ContextLimits::default();
    let registry = stub_registry();
    let snapshot = block_on(registry.gather_default_snapshot(&initial_input(&limits)));
    let mut state = DeliveryState::from_snapshot(&snapshot);
    let mut selected = block_on(registry.select_default_applicable_context(&later_input(&limits)));

    state.commit(&mut selected);
    state.commit(&mut selected);

    assert_eq!(state.delivered_sources.len(), 2);
}

#[test]
fn static_context_reaches_the_conversation() {
    let mut messages = Vec::new();
    stub_registry()
        .append_default_static(
            &StaticContextInput {
                project_context: "the project rules",
                delivery: None,
            },
            &mut messages,
        )
        .expect("the native provider has nothing to acknowledge");

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content(), Some("the project rules"));
}

#[test]
fn initial_selection_is_acknowledged_only_with_the_stable_prefix() {
    let provider = Arc::new(AcknowledgingProvider {
        acknowledgments: AtomicUsize::new(0),
        fail: false,
    });
    let registry = Registry::new(Arc::clone(&provider) as Arc<dyn ContextProvider>);
    let limits = ContextLimits::default();
    let snapshot = block_on(registry.gather_default_snapshot(&initial_input(&limits)));
    assert_eq!(provider.acknowledgments.load(Ordering::SeqCst), 0);

    let mut messages = Vec::new();
    registry
        .append_default_static(
            &StaticContextInput {
                project_context: snapshot.model_visible_text(),
                delivery: snapshot.delivery,
            },
            &mut messages,
        )
        .expect("the host accepts the stable prefix");

    assert_eq!(provider.acknowledgments.load(Ordering::SeqCst), 1);
    assert_eq!(messages[0].content(), Some("initial rules"));
}

#[test]
fn failed_initial_acknowledgment_appends_nothing() {
    let provider = Arc::new(AcknowledgingProvider {
        acknowledgments: AtomicUsize::new(0),
        fail: true,
    });
    let registry = Registry::new(Arc::clone(&provider) as Arc<dyn ContextProvider>);
    let limits = ContextLimits::default();
    let snapshot = block_on(registry.gather_default_snapshot(&initial_input(&limits)));
    let mut messages = vec![Message::system("system prompt")];

    let result = registry.append_default_static(
        &StaticContextInput {
            project_context: snapshot.model_visible_text(),
            delivery: snapshot.delivery,
        },
        &mut messages,
    );

    assert_eq!(result, Err(ContextDeliveryError::Conflict));
    assert_eq!(messages.len(), 1);
}

#[test]
fn later_selection_acknowledges_with_commit_not_with_probe() {
    let provider = Arc::new(AcknowledgingProvider {
        acknowledgments: AtomicUsize::new(0),
        fail: false,
    });
    let registry = Registry::new(Arc::clone(&provider) as Arc<dyn ContextProvider>);
    let limits = ContextLimits::default();
    let mut selected = block_on(registry.select_default_applicable_context(&later_input(&limits)));
    assert_eq!(provider.acknowledgments.load(Ordering::SeqCst), 0);
    let mut messages = Vec::new();
    let mut delivered = DeliveryState::default();

    registry
        .commit_default_selection(&mut messages, &mut delivered, &mut selected)
        .expect("the later selection is committed");

    assert_eq!(provider.acknowledgments.load(Ordering::SeqCst), 1);
    assert!(messages.is_empty());
    assert_eq!(delivered.pending_notes[0].text, "later rules");
    assert_eq!(delivered.delivered_sources, ["src/AGENTS.md"]);
}

#[test]
fn failed_later_acknowledgment_does_not_change_the_prefix_or_ledger() {
    let provider = Arc::new(AcknowledgingProvider {
        acknowledgments: AtomicUsize::new(0),
        fail: true,
    });
    let registry = Registry::new(provider as Arc<dyn ContextProvider>);
    let limits = ContextLimits::default();
    let mut selected = block_on(registry.select_default_applicable_context(&later_input(&limits)));
    let mut messages = vec![Message::system("system prompt")];
    let mut delivered = DeliveryState::default();

    let result = registry.commit_default_selection(&mut messages, &mut delivered, &mut selected);

    assert_eq!(result, Err(ContextDeliveryError::Conflict));
    assert_eq!(messages.len(), 1);
    assert!(delivered.delivered_sources.is_empty());
    assert_eq!(selected.model_visible_text(), "later rules");
    assert_eq!(selected.delivered_sources, ["src/AGENTS.md"]);
}

#[test]
fn the_contract_snapshot_names_every_fragment() {
    let snapshot = minimum_contract_snapshot();

    assert!(snapshot.starts_with("contract: trogonai.shared_model_context.v1\n"));
    for fragment in required_fragments() {
        assert!(snapshot.contains(fragment.label()), "{} is missing", fragment.label());
        assert!(snapshot.contains(fragment.contract_text()));
    }
}

#[test]
fn every_entrypoint_is_inventoried_once() {
    let snapshot = entrypoint_inventory_snapshot();

    for entrypoint in [
        EntryPoint::Interactive,
        EntryPoint::Ask,
        EntryPoint::Acp,
        EntryPoint::Subagent,
    ] {
        let line = format!("- entrypoint: {}\n", entrypoint.label());
        assert_eq!(
            snapshot.matches(line.as_str()).count(),
            1,
            "{} is not inventoried exactly once",
            entrypoint.label()
        );
    }
    assert_eq!(inventory().len(), 4);
}

#[test]
fn every_inventoried_difference_is_accounted_for() {
    for item in inventory() {
        assert!(!item.drift.is_empty(), "{}", item.entrypoint.label());
        assert_eq!(item.drift_status, DriftStatus::Intentional);
        assert!(!item.drift_status.label().is_empty());
    }
}

#[test]
fn the_layout_snapshot_orders_every_entrypoint() {
    let snapshot = entrypoint_layout_snapshot();

    assert!(snapshot.starts_with("contract: trogonai.shared_model_context.v1\n"));
    assert!(snapshot.contains("model_visible_layout:\n"));
    for entrypoint in [
        EntryPoint::Interactive,
        EntryPoint::Ask,
        EntryPoint::Acp,
        EntryPoint::Subagent,
    ] {
        assert!(
            snapshot.contains(&format!("- entrypoint: {}\n", entrypoint.label())),
            "{} has no layout",
            entrypoint.label()
        );
    }
}

#[test]
fn the_git_budget_is_the_contract_fifty_milliseconds() {
    assert_eq!(ProviderLimits::GIT_READ_BUDGET.as_nanos(), 50_000_000);
}

#[derive(Debug)]
struct TransientProvider;

#[async_trait]
impl ContextProvider for TransientProvider {
    fn id(&self) -> &str {
        "transient"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        messages.push(Message::system(format!(
            "{:?} history={}",
            input.interactivity,
            input.history.len()
        )));
    }
}

#[derive(Debug, Default)]
struct TurnCleanupProvider {
    ended: Mutex<Vec<ContextTurnId>>,
}

#[async_trait]
impl ContextProvider for TurnCleanupProvider {
    fn id(&self) -> &str {
        "turn-cleanup"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}

    fn end_context_turn(&self, turn: ContextTurnId) {
        self.ended
            .lock()
            .expect("turn cleanup ledger remains available")
            .push(turn);
    }
}

fn cleanup_registry() -> (Arc<TurnCleanupProvider>, Registry) {
    let provider = Arc::new(TurnCleanupProvider::default());
    let registry = Registry::new(provider.clone());
    (provider, registry)
}

fn system_body(message: &Message) -> &str {
    match message {
        Message::System { content, .. } => content,
        other => panic!("expected a system message, got {other:?}"),
    }
}

fn session() -> SessionRuntime {
    SessionRuntime::new(8)
}

fn transient<'input>(history: &'input [HistoryTurn]) -> TransientContextInput<'input> {
    TransientContextInput {
        workspace_root: Path::new("/repo"),
        host_workspace: None,
        access_scope: None,
        interactivity: Interactivity::Interactive,
        permission_mode: PermissionMode::Ask,
        tracker: None,
        history,
        stale_shell_handles: false,
    }
}

#[test]
fn the_empty_provider_id_matches_the_contract() {
    assert_eq!(EmptyContextProvider.id(), "core.empty_context");
    assert_eq!(EMPTY_CONTEXT_PROVIDER.id(), "core.empty_context");
}

#[test]
fn the_empty_provider_gathers_nothing() {
    let limits = ContextLimits::default();
    let gathered = block_on(EMPTY_CONTEXT_PROVIDER.gather_project_context(&initial_input(&limits)));

    assert_eq!(gathered, ProviderContext::default());
}

#[test]
fn a_registry_over_the_empty_provider_names_it() {
    let registry = Registry::new(Arc::new(EMPTY_CONTEXT_PROVIDER));

    assert_eq!(registry.default_provider().id(), "core.empty_context");
}

#[test]
fn the_empty_provider_appends_nothing() {
    let mut messages = vec![Message::system("already here")];

    EMPTY_CONTEXT_PROVIDER.append_static(
        &StaticContextInput {
            project_context: "ignored",
            delivery: None,
        },
        &mut messages,
    );
    block_on(EMPTY_CONTEXT_PROVIDER.append_transient(
        &TransientContextInput {
            workspace_root: Path::new("/repo"),
            host_workspace: None,
            access_scope: None,
            interactivity: Interactivity::Interactive,
            permission_mode: PermissionMode::Ask,
            tracker: None,
            history: &[],
            stale_shell_handles: false,
        },
        &mut messages,
    ));

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content(), Some("already here"));
}

#[test]
fn a_run_is_interactive_until_something_says_otherwise() {
    assert_eq!(Interactivity::default(), Interactivity::Interactive);
}

#[test]
fn the_registry_writes_the_transient_message_through_its_provider() {
    let registry = Registry::new(Arc::new(TransientProvider));
    let session = session();
    let mut messages = Vec::new();

    block_on(registry.append_default_transient(&transient(session.history()), &mut messages));

    assert_eq!(messages.len(), 1);
    assert_eq!(system_body(&messages[0]), "Interactive history=0");
}

#[test]
fn successful_turn_releases_provider_resources() {
    let (provider, registry) = cleanup_registry();
    let turn = ContextTurnId::scoped("success", 1);
    {
        let _lease = registry.begin_context_turn(turn);
    }

    assert_eq!(provider.ended.lock().expect("cleanup ledger").as_slice(), &[turn]);
}

#[test]
fn cancelling_a_pending_turn_releases_provider_resources() {
    let (provider, registry) = cleanup_registry();
    let turn = ContextTurnId::scoped("cancel", 1);
    let mut pending = Box::pin(async move {
        let _lease = registry.begin_context_turn(turn);
        std::future::pending::<()>().await;
    });
    let mut context = Context::from_waker(Waker::noop());
    assert!(matches!(pending.as_mut().poll(&mut context), Poll::Pending));
    drop(pending);

    assert_eq!(provider.ended.lock().expect("cleanup ledger").as_slice(), &[turn]);
}

#[test]
fn provider_error_path_releases_provider_resources() {
    let (provider, registry) = cleanup_registry();
    let turn = ContextTurnId::scoped("provider-error", 1);
    let result: Result<(), &'static str> = {
        let _lease = registry.begin_context_turn(turn);
        Err("provider failed")
    };

    assert_eq!(result, Err("provider failed"));
    assert_eq!(provider.ended.lock().expect("cleanup ledger").as_slice(), &[turn]);
}

#[test]
fn session_shutdown_releases_all_provider_resources() {
    let (provider, registry) = cleanup_registry();
    let first = ContextTurnId::scoped("session", 1);
    let second = ContextTurnId::scoped("session", 2);
    let session_leases = vec![registry.begin_context_turn(first), registry.begin_context_turn(second)];
    drop(session_leases);

    assert_eq!(
        provider.ended.lock().expect("cleanup ledger").as_slice(),
        &[first, second]
    );
}

#[test]
fn the_transient_record_reports_the_session_by_its_length_rather_than_its_turns() {
    let session = session();
    let rendered = format!("{:?}", transient(session.history()));

    assert!(rendered.contains("history_turns: 0"), "{rendered}");
}
