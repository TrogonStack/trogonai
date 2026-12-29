//! Generated writer ownership and revision contracts.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;
use std::sync::Arc;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::ManagedChildRequest;
use trogonai_harness_session::store_types::SessionSummary;
use trogonai_harness_session::{
    durable_state::DurableHistory,
    durable_state_codec::{decode_state, encode_state},
    layout::WorkspaceRoot,
};
use trogonai_harness_subagent::create_store;
use trogonai_harness_subagent::{
    child_state::{ActiveWork, Registry, Store},
    model_contract::{ModelRequest, request_fingerprint},
    tool_host::options::Defaults,
};
use trogonai_harness_subagent::{configuration::Configuration, control_store, name::SubagentName};
use trogonai_harness_subagent::{
    control_store::Record,
    lifecycle::{Mode, State},
};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ModelId, ProviderId, UnixMillis};
use trogonai_harness_wasmtime_host::SessionBackend;
use trogonai_harness_wasmtime_host::StoreScope;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    relationship_records as rel, scheduler_transactions as tx,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    session_store::SessionError, session_writers as wit,
};
use trogonai_harness_wasmtime_host::{HostState, HostStores, NativeSessionBackend, engine};
use wasmtime::component::{HasSelf, Resource};
use wit::HostStartupWithStore;
use wit::HostWithStore;
use wit::HostWriterWithStore;
#[tokio::test]
async fn owned_writer_commits_conflicts_stops_and_reopens_after_drop() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    native
        .commit_encoded(&support::durable_session("other", 1).1, None)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            assert!(H::open(a, "root".into(), "other".into()).await.is_err());
            assert!(H::open(a, "root".into(), "../root".into()).await.is_err());
            let resource = H::open(a, "root".into(), "root".into()).await.unwrap();
            let rep = resource.rep();
            let first = H::load(a, Resource::new_borrow(rep)).await.unwrap();
            let next = H::commit(
                a,
                Resource::new_borrow(rep),
                first.value.clone(),
                first.revision.clone(),
            )
            .await
            .unwrap();
            let second = H::load(a, Resource::new_borrow(rep)).await.unwrap();
            assert_eq!(second.revision, next);
            assert!(matches!(
                H::commit(a, Resource::new_borrow(rep), first.value, vec![0; 32]).await,
                Err(SessionError::RevisionConflict)
            ));
            assert!(matches!(
                H::commit(a, Resource::new_borrow(rep), second.value, next).await,
                Err(SessionError::Unavailable)
            ));
            a.with(|mut access| wit::HostWriter::drop(access.get(), resource))
                .unwrap();
            let reopened = H::open(a, "root".into(), "root".into()).await.unwrap();
            assert!(H::load(a, Resource::new_borrow(reopened.rep())).await.is_ok());
            a.with(|mut access| wit::HostWriter::drop(access.get(), reopened))
                .unwrap();
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn reserved_startup_refuses_unreserved_and_preserves_park_and_drop() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let mut cap = native.session_store().open_subagent_control_writable(&root).await?;
    let mut json: serde_json::Value = serde_json::from_slice(&create_store::encode_transport(
        &create_store::Record::new(root.clone()),
        &root,
    )?)?;
    json["generation"] = serde_json::json!(3);
    json["entries"] = serde_json::json!(
        ["discarded", "parked", "dropped"]
            .map(|id| serde_json::json!({"operation_id": id, "request_fingerprint": "0".repeat(64), "child_id": id}))
    );
    let record = create_store::decode_transport(&serde_json::to_vec(&json)?, &root)?;
    create_store::Store::new(&mut cap, root).save(&record).await?;
    let scope = trogonai_harness_wasmtime_host::StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(SessionId::new("root")?)?;
    for entry in &record.entries {
        scope.admit_child(
            SessionId::new("root")?,
            entry.clone(),
            trogonai_harness_subagent::configuration::Configuration::new(
                trogonai_harness_subagent::name::SubagentName::new("child")?,
            ),
        )?;
    }
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    )
    .with_store_scope(scope);
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            assert!(
                H::start(a, "root".into(), "unreserved".into(), None, None)
                    .await
                    .is_err()
            );
            assert!(H::start(a, "forged".into(), "parked".into(), None, None).await.is_err());
            let discarded = H::start(a, "root".into(), "discarded".into(), None, None)
                .await
                .unwrap()
                .unwrap();
            H::discard(a, Resource::new_borrow(discarded.rep())).await.unwrap();
            a.with(|mut access| wit::HostStartup::drop(access.get(), discarded))
                .unwrap();
            let parked = H::start(a, "root".into(), "parked".into(), None, None)
                .await
                .unwrap()
                .unwrap();
            a.with(|mut access| wit::HostStartup::park(access.get(), Resource::new_borrow(parked.rep())));
            a.with(|mut access| wit::HostStartup::drop(access.get(), parked))
                .unwrap();
            assert!(
                H::start(a, "root".into(), "parked".into(), None, None)
                    .await
                    .unwrap()
                    .is_none()
            );
            let dropped = H::start(a, "root".into(), "dropped".into(), None, None)
                .await
                .unwrap()
                .unwrap();
            a.with(|mut access| wit::HostStartup::drop(access.get(), dropped))
                .unwrap();
        })
        .await?;
    assert!(native.load_encoded(&SessionId::new("discarded")?).await?.is_none());
    assert!(native.load_encoded(&SessionId::new("parked")?).await?.is_some());
    assert!(native.load_encoded(&SessionId::new("dropped")?).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn managed_start_refuses_missing_or_mismatched_durable_operation() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let child = SessionId::new("reserved")?;
    let request = ModelRequest::Run {
        task: "hello".into(),
        model: None,
        effort: None,
        access: trogonai_harness_subagent::ChildAccess::Full,
        isolation: trogonai_harness_subagent::ChildIsolation::Shared,
    };
    let mut registry = Registry::new("root")?;
    registry.append_one_off(
        "reserved",
        ActiveWork {
            id: "operation".into(),
            request_fingerprint: request_fingerprint(&request),
            message: "hello".into(),
            root_user_intent_context: String::new(),
            root_user_messages: Vec::new(),
            root_user_evidence_complete: false,
            permission_mode: trogonai_harness_contracts::PermissionMode::Yolo,
            created_at_ms: 1,
        },
    )?;
    let mut capability = native.session_store().open_subagent_control_writable(&root).await?;
    Store::new(&mut capability, root.clone()).save(&registry).await?;
    let backend = NativeSessionBackend::new(native.clone());
    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(SessionId::new("root")?)?;
    let mut input = ManagedChildRequest {
        parent: root,
        child: child.clone(),
        work: "forged".into(),
        defaults: Defaults {
            provider: ProviderId::Gateway,
            model: ModelId::new("rust/test1")?,
            effort: Default::default(),
            fast_mode: false,
            service_tier: Default::default(),
            conversation_language: Default::default(),
        },
        request,
        permission_mode: trogonai_harness_contracts::PermissionMode::Yolo,
        timestamp: UnixMillis::new(1),
    };
    assert!(
        backend
            .ensure_managed(scope.clone(), "root".into(), serde_json::to_vec(&input)?)
            .await
            .is_err()
    );
    input.work = "operation".into();
    assert!(
        backend
            .ensure_managed(scope.clone(), "root".into(), serde_json::to_vec(&input)?)
            .await
            .is_err(),
        "guest-writable registry cannot serve as independent admission"
    );
    input.request = ModelRequest::Run {
        task: "changed".into(),
        model: None,
        effort: None,
        access: trogonai_harness_subagent::ChildAccess::Full,
        isolation: trogonai_harness_subagent::ChildIsolation::Shared,
    };
    assert!(
        backend
            .ensure_managed(scope.clone(), "root".into(), serde_json::to_vec(&input)?)
            .await
            .is_err()
    );
    input.child = SessionId::new("unreserved")?;
    assert!(
        backend
            .ensure_managed(scope.clone(), "root".into(), serde_json::to_vec(&input)?)
            .await
            .is_err()
    );
    assert!(native.load_encoded(&child).await?.is_none());
    assert!(native.load_encoded(&input.child).await?.is_none());
    scope.admit_managed(registry.children[0].clone())?;
    input.child = child.clone();
    input.request = ModelRequest::Run {
        task: "hello".into(),
        model: None,
        effort: None,
        access: trogonai_harness_subagent::ChildAccess::Full,
        isolation: trogonai_harness_subagent::ChildIsolation::Shared,
    };
    backend
        .ensure_managed(scope, "root".into(), serde_json::to_vec(&input)?)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    assert!(native.load_encoded(&child).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn ordinary_listing_preserves_summary_and_workspace_scope() -> anyhow::Result<()> {
    let native = support::native_session_store();
    for (id, workspace) in [("root", "/workspace"), ("other", "/other")] {
        let (_, encoded) = support::durable_session(id, 1);
        let mut state = decode_state(std::str::from_utf8(&encoded)?, Default::default())?;
        state.workspace_root = WorkspaceRoot::new(workspace).unwrap();
        state.history = DurableHistory::new(vec![HistoryTurn::from(AssistantHistoryTurn::new(
            UserTurn::new("question"),
            "answer",
        ))]);
        let mut value = String::new();
        encode_state(&mut value, &state)?;
        native.commit_encoded(value.as_bytes(), None).await?;
    }
    let backend = NativeSessionBackend::new(native);
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    scope.admit_root(trogonai_harness_types::SessionId::new("root")?)?;
    let page = backend
        .ordinary_list(scope, "root".into(), None, 32)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let summaries: Vec<SessionSummary> = serde_json::from_slice(&page.records)?;
    assert!(page.next.is_none());
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id.as_str(), "root");
    assert_eq!(summaries[0].history_len, 1);
    assert_eq!(summaries[0].workspace_root.as_ref().unwrap().as_str(), "/workspace");
    Ok(())
}

#[tokio::test]
async fn reserved_initial_attachment_is_host_admitted_and_replays_once() -> anyhow::Result<()> {
    reserved_attachment(false).await
}

#[tokio::test]
async fn reserved_pristine_child_recovers_initial_attachment_without_duplication() -> anyhow::Result<()> {
    reserved_attachment(true).await
}

async fn reserved_attachment(interrupted_start: bool) -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let child = SessionId::new("ordinary-child")?;
    if interrupted_start {
        native
            .commit_encoded(&support::durable_session("ordinary-child", 1).1, None)
            .await?;
    }
    let mut json: serde_json::Value = serde_json::from_slice(&create_store::encode_transport(
        &create_store::Record::new(root.clone()),
        &root,
    )?)?;
    json["generation"] = serde_json::json!(1);
    json["entries"] = serde_json::json!([{"operation_id":"create-ordinary", "request_fingerprint":"0".repeat(64), "child_id":"ordinary-child"}]);
    let reservation = create_store::decode_transport(&serde_json::to_vec(&json)?, &root)?;
    let configuration = Configuration::new(SubagentName::new("ordinary")?);
    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(root.clone())?;
    scope.admit_child(root.clone(), reservation.entries[0].clone(), configuration.clone())?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    )
    .with_store_scope(scope);
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            let root_tx = <H as tx::HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true)
                .await
                .unwrap();
            <H as tx::HostTransactionWithStore<HostState>>::load(
                a,
                Resource::new_borrow(root_tx.rep()),
                tx::RecordKind::Reservation,
            )
            .await
            .unwrap();
            <H as tx::HostTransactionWithStore<HostState>>::save(
                a,
                Resource::new_borrow(root_tx.rep()),
                tx::RecordKind::Reservation,
                create_store::encode_transport(&reservation, &root).unwrap(),
            )
            .await
            .unwrap();
            a.with(|mut access| <HostState as tx::HostTransaction>::drop(access.get(), root_tx))
                .unwrap();
            let initial =
                <H as tx::HostWithStore<HostState>>::open(a, "root".into(), "ordinary-child".into(), true).await;
            if interrupted_start {
                let initial = initial.unwrap();
                a.with(|mut access| <HostState as tx::HostTransaction>::drop(access.get(), initial))
                    .unwrap();
            } else {
                assert!(matches!(initial, Err(tx::TransactionError::NotFound)));
            }
            let startup =
                <H as wit::HostWithStore<HostState>>::start(a, "root".into(), "ordinary-child".into(), None, None)
                    .await
                    .unwrap();
            assert_eq!(startup.is_none(), interrupted_start);
            let child_tx = <H as tx::HostWithStore<HostState>>::open(a, "root".into(), "ordinary-child".into(), true)
                .await
                .unwrap();
            assert!(
                <H as tx::HostTransactionWithStore<HostState>>::load(
                    a,
                    Resource::new_borrow(child_tx.rep()),
                    tx::RecordKind::Control
                )
                .await
                .unwrap()
                .is_none()
            );
            let indexed = <H as rel::HostWithStore<HostState>>::ensure_child(
                a,
                "root".into(),
                "root".into(),
                "ordinary-child".into(),
            )
            .await
            .unwrap();
            assert!(indexed.changed);
            let record = initial_control(child.clone(), root.clone(), configuration.clone());
            <H as tx::HostTransactionWithStore<HostState>>::save(
                a,
                Resource::new_borrow(child_tx.rep()),
                tx::RecordKind::Control,
                record.render().into_bytes(),
            )
            .await
            .unwrap();
            a.with(|mut access| <HostState as tx::HostTransaction>::drop(access.get(), child_tx))
                .unwrap();
            if let Some(startup) = startup {
                a.with(|mut access| {
                    <HostState as wit::HostStartup>::park(access.get(), Resource::new_borrow(startup.rep()));
                    <HostState as wit::HostStartup>::drop(access.get(), startup)
                })
                .unwrap();
            }
            assert!(
                <H as wit::HostWithStore<HostState>>::start(a, "root".into(), "ordinary-child".into(), None, None)
                    .await
                    .unwrap()
                    .is_none()
            );
            let replay = <H as rel::HostWithStore<HostState>>::ensure_child(
                a,
                "root".into(),
                "root".into(),
                "ordinary-child".into(),
            )
            .await
            .unwrap();
            assert!(!replay.changed);
            let writer = <H as wit::HostWithStore<HostState>>::open(a, "root".into(), "ordinary-child".into())
                .await
                .unwrap();
            assert!(
                <H as wit::HostWriterWithStore<HostState>>::load(a, Resource::new_borrow(writer.rep()))
                    .await
                    .is_ok()
            );
        })
        .await?;
    assert!(native.load_encoded(&child).await?.is_some());
    Ok(())
}

fn initial_control(
    child_id: trogonai_harness_types::SessionId,
    parent: trogonai_harness_types::SessionId,
    configuration: trogonai_harness_subagent::configuration::Configuration,
) -> trogonai_harness_subagent::control_store::Record {
    Record {
        child_id,
        generation: 0,
        parent_id: Some(parent),
        mode: Mode::Persistent,
        configuration,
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
        created_at_ms: trogonai_harness_types::UnixMillis::new(1),
        updated_at_ms: trogonai_harness_types::UnixMillis::new(1),
        worktree: None,
    }
}

#[tokio::test]
async fn bounded_summary_pages_recover_every_admitted_child() -> anyhow::Result<()> {
    let native = support::native_session_store();
    let root = SessionId::new("root")?;
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    for number in 0..7 {
        let id = SessionId::new(format!("child-{number}"))?;
        native
            .commit_encoded(&support::durable_session(id.as_str(), number + 2).1, None)
            .await?;
        let mut cap = native.session_store().open_subagent_control_writable(&id).await?;
        control_store::Store::new(&mut cap, id.clone())
            .save(&initial_control(
                id,
                root.clone(),
                Configuration::new(SubagentName::new("child")?),
            ))
            .await?;
    }
    native
        .commit_encoded(&support::durable_session("unrelated-root", 11).1, None)
        .await?;
    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(root)?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    )
    .with_store_scope(scope);
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            assert!(matches!(
                H::list_summaries(a, "root".into(), None, 33).await,
                Err(SessionError::TooLarge)
            ));
            let mut cursor = None;
            let mut seen = std::collections::BTreeSet::new();
            let mut pages = 0;
            loop {
                let page = H::list_summaries(a, "root".into(), cursor, 2).await.unwrap();
                assert!(page.records.len() <= 256 * 1024);
                let records: Vec<SessionSummary> = serde_json::from_slice(&page.records).unwrap();
                assert!(records.len() <= 2);
                for record in records {
                    assert_ne!(record.id.as_str(), "unrelated-root");
                    assert!(
                        seen.insert(record.id.as_str().to_owned()),
                        "no duplicate summary across stable pages"
                    );
                }
                pages += 1;
                match page.next {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
                assert!(pages < 10);
            }
            assert!(pages > 1);
            assert_eq!(seen.len(), 8);
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn relationship_changes_require_the_recorded_direct_parent() -> anyhow::Result<()> {
    let native = support::native_session_store();
    let root = SessionId::new("root")?;
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    for (name, parent) in [("left", "root"), ("right", "root"), ("nested", "left")] {
        let (id, bytes) = support::durable_session(name, 2);
        native.commit_encoded(&bytes, None).await?;
        let mut cap = native.session_store().open_subagent_control_writable(&id).await?;
        control_store::Store::new(&mut cap, id.clone())
            .save(&initial_control(
                id,
                SessionId::new(parent)?,
                Configuration::new(SubagentName::new(name)?),
            ))
            .await?;
    }
    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(root)?;
    let backend = NativeSessionBackend::new(native);
    let ensure = |parent: &str, child: &str| {
        backend.relationship_ensure_child(scope.clone(), "root".into(), parent.into(), child.into())
    };
    let lookup = |parent: &str, child: &str| {
        backend.relationship_lookup_slot(scope.clone(), "root".into(), parent.into(), child.into())
    };
    let remove = |parent: &str, child: &str| {
        backend.relationship_remove_child(scope.clone(), "root".into(), parent.into(), child.into())
    };
    assert!(ensure("root", "left").await.unwrap().changed);
    let linked = ensure("left", "nested").await.unwrap();
    assert!(linked.changed);
    for (parent, child) in [
        ("right", "nested"),
        ("root", "nested"),
        ("left", "right"),
        ("left", "left"),
        ("left", "root"),
    ] {
        assert!(matches!(
            ensure(parent, child).await,
            Err(rel::IndexError::SessionNotFound)
        ));
        assert!(matches!(
            lookup(parent, child).await,
            Err(rel::IndexError::SessionNotFound)
        ));
        assert!(matches!(
            remove(parent, child).await,
            Err(rel::IndexError::SessionNotFound)
        ));
    }
    assert_eq!(lookup("left", "nested").await.unwrap().unwrap().slot, linked.slot);
    assert!(!ensure("left", "nested").await.unwrap().changed);
    assert!(remove("left", "nested").await.unwrap());
    assert!(lookup("left", "nested").await.unwrap().is_none());
    Ok(())
}
