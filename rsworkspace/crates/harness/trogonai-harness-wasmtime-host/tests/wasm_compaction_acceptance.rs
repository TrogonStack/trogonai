//! Model context compaction through the production guest and canonical disk stores.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/wasm_compaction.rs"]
mod compaction;
#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;
#[allow(dead_code, reason = "shared disk fixture supports additional role journeys")]
#[path = "support/wasm_restart_disk.rs"]
mod wasm_restart_disk;

use compaction::{Guest, ProjectionFailure, Provider, journal};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_agent::portable_journal::JournalEvent;
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_session::durable_state::DurableHistory;
use trogonai_harness_session::session_envelope::{encode_component_state, encode_session_envelope};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;
use trogonai_harness_types::{HistoryTurn, SessionId};
use trogonai_harness_wasmtime_host::SessionBackend;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::Disposition;
use wasm_restart_disk::Disk;

fn canonical_only_usage() -> trogonai_harness_session::reply_usage::ReplyUsage {
    trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([91; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(13),
            output_tokens: Some(5),
            ..Default::default()
        },
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn an_empty_history_usage_repair_preserves_canonical_only_receipts_and_retries_a_cas_failure()
-> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(Provider::default());
    let fault = Arc::new(ProjectionFailure::usage_only(disk.backend().await?));
    let mut guest = Guest::open(&disk, fault.clone(), provider.clone(), None).await?;
    let session = SessionId::new(guest.id.clone())?;
    let namespace = JournalId::new("empty-history-usage")?;
    guest.attach(&disk, &session, namespace.clone()).await?;
    fault.arm();
    let receipt = guest.prompt("first", "first paid reply").await?;
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(fault.injected.load(Ordering::SeqCst));
    let calls = provider.calls.load(Ordering::SeqCst);
    assert_eq!(calls, 1);
    let mut durable = Journal::open(journal(&disk).await?, namespace.clone()).await?;
    assert!(durable.state().history().is_empty());
    assert_eq!(durable.state().reply_usage().receipts().len(), 1);
    let acknowledged = durable.state().reply_usage().clone();
    durable.snapshot().await?;
    drop(durable);
    drop(guest);
    compaction::add_canonical_usage(&disk, &session, canonical_only_usage()).await?;
    let controls = compaction::canonical_state(&disk, session.as_str()).await?;
    assert!(controls.history.turns().is_empty());
    let mut expected = controls.reply_usage.clone();
    for reply in acknowledged.receipts() {
        expected.record(reply.clone())?;
    }
    let conflict = Arc::new(ProjectionFailure::usage_conflict(disk.backend().await?));
    let recovered = journal(&disk).await?;
    recovered.takeover(&namespace).await?;
    let refused = Guest::open(
        &disk,
        conflict.clone(),
        provider.clone(),
        Some((&session, recovered, namespace.clone())),
    )
    .await;
    assert!(
        refused.is_err(),
        "an uncommitted usage repair cannot acknowledge reopen"
    );
    assert!(conflict.injected.load(Ordering::SeqCst));
    let mut raced = controls.clone();
    raced.updated_at = raced.updated_at.plus(std::time::Duration::from_millis(1)).unwrap();
    assert_eq!(compaction::canonical_state(&disk, session.as_str()).await?, raced);
    for _ in 0..2 {
        let recovered = journal(&disk).await?;
        recovered.takeover(&namespace).await?;
        let guest = Guest::open(
            &disk,
            disk.backend().await?,
            provider.clone(),
            Some((&session, recovered, namespace.clone())),
        )
        .await?;
        let state = compaction::canonical_state(&disk, session.as_str()).await?;
        assert_eq!(state.history, controls.history);
        assert_eq!(state.permission_state, controls.permission_state);
        assert_eq!(state.reply_usage, expected);
        assert_eq!(state.total_input_tokens, 20);
        assert_eq!(state.total_output_tokens, 8);
        assert_eq!(provider.calls.load(Ordering::SeqCst), calls);
        drop(guest);
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn an_equal_history_conflicting_usage_receipt_is_refused_without_dispatch() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(Provider::default());
    let mut guest = Guest::open(&disk, disk.backend().await?, provider.clone(), None).await?;
    let session = SessionId::new(guest.id.clone())?;
    let namespace = JournalId::new("conflicting-usage")?;
    guest.attach(&disk, &session, namespace.clone()).await?;
    drop(guest);
    let reply = canonical_only_usage();
    compaction::add_canonical_usage(&disk, &session, reply.clone()).await?;
    let original = compaction::canonical_state(&disk, session.as_str()).await?;
    let store = journal(&disk).await?;
    let mut durable = Journal::open(store.clone(), namespace.clone()).await?;
    let mut conflicting = reply;
    conflicting.usage.input_tokens = Some(99);
    durable.append(JournalEvent::ReplyUsage(conflicting)).await?;
    durable.snapshot().await?;
    drop(durable);
    store.takeover(&namespace).await?;
    assert!(
        Guest::open(
            &disk,
            disk.backend().await?,
            provider.clone(),
            Some((&session, store, namespace)),
        )
        .await
        .is_err(),
        "equal histories cannot hide conflicting accounting"
    );
    assert_eq!(compaction::canonical_state(&disk, session.as_str()).await?, original);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_compactor_usage_only_journal_lag_is_repaired_on_reopen_without_provider_dispatch() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(Provider::default());
    let fault = Arc::new(ProjectionFailure::usage_only(disk.backend().await?));
    let mut guest = Guest::open(&disk, fault.clone(), provider.clone(), None).await?;
    let session = SessionId::new(guest.id.clone())?;
    let namespace = JournalId::new("compaction-usage-only")?;
    guest.attach(&disk, &session, namespace.clone()).await?;
    guest
        .prompt_images("old", "old context", vec![compaction::image()])
        .await?;
    guest.prompt("recent", "recent context").await?;
    let original = compaction::canonical_state(&disk, session.as_str()).await?;
    let calls = provider.calls.load(Ordering::SeqCst);
    fault.arm();
    let receipt = guest.prompt("compact", "/compact").await?;
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(fault.injected.load(Ordering::SeqCst));
    assert_eq!(provider.calls.load(Ordering::SeqCst), calls + 1);
    let unchanged = compaction::canonical_state(&disk, session.as_str()).await?;
    assert_eq!(unchanged.history, original.history);
    assert_eq!(unchanged.reply_usage, original.reply_usage);
    let mut durable = Journal::open(journal(&disk).await?, namespace.clone()).await?;
    assert_eq!(durable.state().history(), original.history.turns());
    assert_eq!(
        durable.state().context_history_start(),
        original.history.context_start()
    );
    assert_eq!(
        durable.state().reply_usage().receipts().len(),
        original.reply_usage.receipts().len() + 1
    );
    let acknowledged = durable.state().reply_usage().clone();
    assert_eq!(acknowledged.total().input_tokens, Some(original.total_input_tokens + 7));
    assert_eq!(
        acknowledged.total().output_tokens,
        Some(original.total_output_tokens + 3)
    );
    durable.snapshot().await?;
    drop(durable);
    guest.confirm_permission(session.clone()).await?;
    drop(guest);
    compaction::current_projection_controls(&disk, &session, true).await?;
    let controls = compaction::canonical_state(&disk, session.as_str()).await?;
    assert_eq!(controls.permission_state.rules().len(), 1);
    assert!(!controls.component_images.is_empty());
    assert!(controls.component_images.values().all(Option::is_none));
    for _ in 0..2 {
        let recovered = journal(&disk).await?;
        recovered.takeover(&namespace).await?;
        let guest = Guest::open(
            &disk,
            disk.backend().await?,
            provider.clone(),
            Some((&session, recovered, namespace.clone())),
        )
        .await?;
        assert_eq!(provider.calls.load(Ordering::SeqCst), calls + 1);
        let state = compaction::canonical_state(&disk, session.as_str()).await?;
        assert_eq!(state.history, original.history);
        assert_eq!(state.permission_state, controls.permission_state);
        assert_eq!(state.component_images, controls.component_images);
        assert_eq!(
            state.reply_usage, acknowledged,
            "reopen must repair the paid receipt without changing history"
        );
        assert_eq!(state.total_input_tokens, acknowledged.total().input_tokens.unwrap_or(0));
        assert_eq!(
            state.total_output_tokens,
            acknowledged.total().output_tokens.unwrap_or(0)
        );
        drop(guest);
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_compacted_guest_repairs_an_acknowledged_replacement_without_replaying_a_provider() -> anyhow::Result<()> {
    for after_write in [false, true] {
        let disk = Disk::new()?;
        let provider = Arc::new(Provider::default());
        let fault = Arc::new(ProjectionFailure::new(disk.backend().await?, after_write));
        let mut guest = Guest::open(&disk, fault.clone(), provider.clone(), None).await?;
        let session = SessionId::new(guest.id.clone())?;
        let namespace = JournalId::new("compaction-acceptance")?;
        guest.attach(&disk, &session, namespace.clone()).await?;
        guest
            .prompt_images("old", "OLD_CONTEXT_SENTINEL", vec![compaction::image()])
            .await?;
        guest.prompt("recent", "RECENT_CONTEXT_SENTINEL").await?;
        let original = compaction::canonical_state(&disk, session.as_str()).await?;
        let pending = guest.follow_up("pending", "queued after compaction").await?;
        assert_eq!(pending.disposition, Disposition::Accepted);
        let receipt = guest.prompt("compact", "/compact").await?;
        assert!(
            fault.injected.load(Ordering::SeqCst),
            "the real compaction must reach canonical projection"
        );
        assert_eq!(
            receipt.disposition,
            Disposition::Rejected,
            "lost canonical acknowledgement must stop the runtime"
        );
        let mut durable = Journal::open(journal(&disk).await?, namespace.clone()).await?;
        assert!(
            durable
                .state()
                .history()
                .iter()
                .any(|turn| matches!(turn, HistoryTurn::CompactedSummary(_)))
        );
        assert!(
            durable
                .state()
                .pending_inputs()
                .any(|input| input.input.id.as_str() == "follow_up/pending")
        );
        let calls = provider.calls.load(Ordering::SeqCst);
        let acknowledged_usage = durable.state().reply_usage().total();
        durable.snapshot().await?;
        drop(durable);
        let stopped = guest.prompt("blocked", "must not reach the provider").await?;
        assert_eq!(stopped.disposition, Disposition::Rejected);
        assert_eq!(provider.calls.load(Ordering::SeqCst), calls);
        guest.confirm_permission(session.clone()).await?;
        drop(guest);
        compaction::current_projection_controls(&disk, &session, !after_write).await?;
        let canonical_controls = compaction::canonical_state(&disk, session.as_str()).await?;
        assert_eq!(canonical_controls.permission_state.rules().len(), 1);
        let recovered = journal(&disk).await?;
        recovered.takeover(&namespace).await?;
        let mut guest = Guest::open(
            &disk,
            Arc::new(ProjectionFailure::observing(disk.backend().await?)),
            provider.clone(),
            Some((&session, recovered, namespace)),
        )
        .await?;
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            calls,
            "opening recovery dispatches neither model nor tools"
        );
        let state = compaction::canonical_state(&disk, session.as_str()).await?;
        assert!(state.history.context_start() > 0);
        assert!(state.history.turns().starts_with(original.history.turns()));
        assert_eq!(state.permission_state, canonical_controls.permission_state);
        assert_eq!(state.component_images, canonical_controls.component_images);
        assert!(
            !state.component_images.is_empty(),
            "the archived image retains its canonical availability"
        );
        assert_eq!(state.total_input_tokens, acknowledged_usage.input_tokens.unwrap_or(0));
        assert_eq!(state.total_output_tokens, acknowledged_usage.output_tokens.unwrap_or(0));
        let retry = guest.prompt("compact", "/compact").await?;
        assert_eq!(retry.disposition, Disposition::Accepted);
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            calls,
            "the compact command receipt survives restart"
        );
        guest.prompt("after", "continue").await?;
        assert_eq!(
            compaction::canonical_state(&disk, session.as_str())
                .await?
                .component_images,
            canonical_controls.component_images,
            "subsequent prompts cannot resurrect explicit image tombstones from retained journal input"
        );
        let requests = provider.requests.lock().unwrap();
        let messages = format!("{:?}", requests.last().unwrap().messages);
        assert!(!messages.contains("OLD_CONTEXT_SENTINEL"), "{messages}");
        assert!(messages.contains("RECENT_CONTEXT_SENTINEL"), "{messages}");
        assert!(messages.contains("COMPACTED_CONTEXT"), "{messages}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_compaction_witness_for_unrelated_history_cannot_replace_canonical_history() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(Provider::default());
    let mut guest = Guest::open(&disk, disk.backend().await?, provider.clone(), None).await?;
    guest.prompt("real", "canonical input").await?;
    let id = SessionId::new(guest.id.clone())?;
    let canonical = compaction::canonical_state(&disk, id.as_str()).await?;
    drop(guest);
    let namespace = JournalId::new("unrelated-compaction")?;
    let store = journal(&disk).await?;
    let mut journal = Journal::open(store.clone(), namespace.clone()).await?;
    journal
        .append(JournalEvent::TurnCommitted(HistoryTurn::from(
            AssistantHistoryTurn::new(
                trogonai_harness_types::UserTurn::new("forged unrelated input"),
                "answer",
            ),
        )))
        .await?;
    let replacement = journal.state().prepare_history_replacement(
        CompactedSummaryHistoryTurn::new("forged summary", 1, 1),
        None,
        None,
        None,
    )?;
    journal
        .append(JournalEvent::ContextCompacted(Box::new(replacement)))
        .await?;
    journal.snapshot().await?;
    drop(journal);
    store.takeover(&namespace).await?;
    let calls = provider.calls.load(Ordering::SeqCst);
    let refused = Guest::open(
        &disk,
        disk.backend().await?,
        provider.clone(),
        Some((&id, store, namespace)),
    )
    .await;
    assert!(
        refused.is_err(),
        "a structurally valid replacement is not authority over another canonical source"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), calls);
    assert_eq!(compaction::canonical_state(&disk, id.as_str()).await?, canonical);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_reopened_guest_keeps_an_explicit_image_tombstone_on_its_next_ordinary_turn() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(Provider::default());
    let mut guest = Guest::open(&disk, disk.backend().await?, provider.clone(), None).await?;
    let id = SessionId::new(guest.id.clone())?;
    let namespace = JournalId::new("tombstone-reopen")?;
    guest.attach(&disk, &id, namespace.clone()).await?;
    guest
        .prompt_images("image", "retain archived image", vec![compaction::image()])
        .await?;
    guest.confirm_permission(id.clone()).await?;
    drop(guest);
    compaction::current_projection_controls(&disk, &id, true).await?;
    let controls = compaction::canonical_state(&disk, id.as_str()).await?;
    assert!(controls.component_images.values().all(Option::is_none));
    assert!(!controls.component_images.is_empty());
    let journal = journal(&disk).await?;
    journal.takeover(&namespace).await?;
    let calls = provider.calls.load(Ordering::SeqCst);
    let mut guest = Guest::open(
        &disk,
        disk.backend().await?,
        provider.clone(),
        Some((&id, journal, namespace)),
    )
    .await?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), calls);
    guest.prompt("after", "ordinary continuation").await?;
    let state = compaction::canonical_state(&disk, id.as_str()).await?;
    assert_eq!(
        state.component_images, controls.component_images,
        "a confirmed image tombstone must survive a real ordinary guest turn"
    );
    assert_eq!(state.permission_state, controls.permission_state);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn canonical_native_compaction_keeps_archived_image_attachments_loadable() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(Provider::default());
    let mut guest = Guest::open(&disk, disk.backend().await?, provider, None).await?;
    guest
        .prompt_images("image", "archived image", vec![compaction::image()])
        .await?;
    guest.prompt("recent", "retained turn").await?;
    let id = guest.id.clone();
    drop(guest);
    let mut next = compaction::canonical_state(&disk, &id).await?;
    assert!(!next.component_images.is_empty());
    let original = next.history.turns().to_vec();
    let mut journal = Journal::open(journal(&disk).await?, JournalId::new("canonical-native-compaction")?).await?;
    for turn in &original {
        journal.append(JournalEvent::TurnCommitted(turn.clone())).await?;
    }
    let replacement = journal.state().prepare_history_replacement(
        CompactedSummaryHistoryTurn::new("native summary", 1, 1),
        None,
        Some(trogonai_harness_types::ContextHistoryCut {
            turns: 1,
            ..Default::default()
        }),
        None,
    )?;
    journal
        .append(JournalEvent::ContextCompacted(Box::new(replacement)))
        .await?;
    let expected = journal.state().history().to_vec();
    let context_start = journal.state().context_history_start();
    next.history = DurableHistory::restored(expected.clone(), context_start).unwrap();
    let encoded = encode_component_state(&next)?;
    let images = next
        .component_images
        .iter()
        .filter_map(|(digest, image)| image.as_ref().map(|image| (digest.clone(), image.clone())))
        .collect();
    let envelope = encode_session_envelope(&encoded, &images, &[]);
    let backend = disk.backend().await?;
    let scope = disk.scope();
    let saved = backend
        .session_load(&scope, id.clone())
        .await
        .map_err(|error| anyhow::anyhow!("native load: {error:?}"))?
        .unwrap();
    let published = backend
        .session_commit(&scope, id.clone(), envelope.into_bytes(), Some(saved.revision))
        .await;
    assert!(
        published.is_ok(),
        "native compaction must publish archived image attachments: {published:?}"
    );
    let restored = compaction::canonical_state(&disk, &id).await?;
    assert!(restored.history.turns().starts_with(&original));
    assert_eq!(restored.history.context_start(), context_start);
    assert_eq!(
        restored.history.turns(),
        expected,
        "canonical native history must exactly match the acknowledged journal projection"
    );
    assert_eq!(restored.component_images, next.component_images);
    Ok(())
}
