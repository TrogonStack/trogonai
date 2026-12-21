use std::time::Duration;

use buffa::{Message, MessageField};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use trogonai_proto::rex::v1::{
    AdapterStarted, AdapterStateReset, BlockCreated, BlockSummary, ChildExited, EventEnvelope, HostSnapshot,
    ProgramStatusChanged, ProgramStatusKey, ProgramStatusRecord, ProgramStatusRemoved, SessionCreated,
    SessionResyncRequired, SessionSnapshot, SessionView, SessionViewChanged, WindowActiveChanged, WindowClosed,
    WindowView, event_envelope,
};

use super::*;
use crate::event_sink::NormalizedEvent;
use crate::subjects::{BlockKey, EventKind, EventSubject, EventTarget, HostAlias, SessionKey, WindowKey};

const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const SESSION_KEY: &str = "8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const WINDOW_ID: &str = "window:3173db30-c5f2-4c89-b344-d9a4fd7db621";
const BLOCK_ID: &str = "block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";

fn session_key() -> SessionKey {
    SessionKey::new(SESSION_KEY).expect("session key")
}

fn session_subject(event: EventKind) -> EventSubject {
    EventSubject::new(
        HostAlias::new("host-a").expect("host"),
        EventTarget::Session(session_key()),
        event,
    )
    .expect("subject")
}

fn adapter_subject(event: EventKind) -> EventSubject {
    EventSubject::new(HostAlias::new("host-a").expect("host"), EventTarget::Adapter, event).expect("subject")
}

fn block_subject(event: EventKind) -> EventSubject {
    EventSubject::new(
        HostAlias::new("host-a").expect("host"),
        EventTarget::Block {
            session: session_key(),
            block: BlockKey::new("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3").expect("block key"),
        },
        event,
    )
    .expect("subject")
}

fn event(subject: EventSubject, data: event_envelope::Data) -> NormalizedEvent {
    let envelope = EventEnvelope {
        event_id: Some(format!("evt-{}", subject.event().as_terminal())),
        event_type: Some(subject.event().as_terminal().to_owned()),
        state_epoch: Some("epoch-1".to_owned()),
        data: Some(data),
        ..EventEnvelope::default()
    };
    NormalizedEvent::new(subject, envelope).expect("normalized event")
}

fn block() -> BlockSummary {
    BlockSummary {
        block_id: Some(BLOCK_ID.to_owned()),
        session_id: Some(SESSION_ID.to_owned()),
        window_id: Some(WINDOW_ID.to_owned()),
        display_name: Some("shell".to_owned()),
        creator_name: Some("com.superlogical.terminal".to_owned()),
        flavor: Some("com.superlogical.terminal.shell".to_owned()),
        host_id: Some("rex-host-a".to_owned()),
        ..BlockSummary::default()
    }
}

fn view(revision: u64, display_name: &str) -> SessionView {
    SessionView {
        session_id: Some(SESSION_ID.to_owned()),
        display_name: Some(display_name.to_owned()),
        revision: Some(revision),
        active_window_id: Some(WINDOW_ID.to_owned()),
        windows: vec![WindowView {
            window_id: Some(WINDOW_ID.to_owned()),
            display_name: Some("tab".to_owned()),
            ..WindowView::default()
        }],
    }
}

fn started() -> event_envelope::Data {
    event_envelope::Data::AdapterStarted(Box::new(AdapterStarted {
        adapter_instance: Some("adapter-1".to_owned()),
        host_id: Some("rex-host-a".to_owned()),
        rex_instance_id: Some("instance-1".to_owned()),
        rex_version: Some("1.0.1".to_owned()),
        api_revision: Some(31),
        ..AdapterStarted::default()
    }))
}

fn session_created() -> event_envelope::Data {
    event_envelope::Data::SessionCreated(Box::new(SessionCreated {
        session_id: Some(SESSION_ID.to_owned()),
        display_name: Some("work".to_owned()),
    }))
}

fn view_changed(revision: u64, display_name: &str) -> event_envelope::Data {
    event_envelope::Data::SessionViewChanged(Box::new(SessionViewChanged {
        view: MessageField::some(view(revision, display_name)),
    }))
}

fn block_created() -> event_envelope::Data {
    event_envelope::Data::BlockCreated(Box::new(BlockCreated {
        block: MessageField::some(block()),
        session_revision: Some(1),
    }))
}

fn program_status(record_id: &str, root: bool, state: &str, title: &str) -> event_envelope::Data {
    event_envelope::Data::ProgramStatusChanged(Box::new(ProgramStatusChanged {
        session_id: Some(SESSION_ID.to_owned()),
        block_id: Some(BLOCK_ID.to_owned()),
        record_id: Some(record_id.to_owned()),
        record: MessageField::some(ProgramStatusRecord {
            record_id: Some(record_id.to_owned()),
            root: Some(root),
            state: Some(state.to_owned()),
            title: Some(title.to_owned()),
            ..ProgramStatusRecord::default()
        }),
        reason: Some("report".to_owned()),
    }))
}

fn status_removed(record_id: &str) -> event_envelope::Data {
    event_envelope::Data::ProgramStatusRemoved(Box::new(ProgramStatusRemoved {
        session_id: Some(SESSION_ID.to_owned()),
        block_id: Some(BLOCK_ID.to_owned()),
        record_keys: vec![ProgramStatusKey {
            record_id: Some(record_id.to_owned()),
            root: Some(record_id.is_empty()),
        }],
        reason: Some("clear".to_owned()),
    }))
}

fn projection() -> InMemoryProjection {
    let projection = InMemoryProjection::new(StateEpoch::new("epoch-1").expect("epoch"), "instance-1");
    projection.set_adapter_identity("adapter-1", "rex-host-a", "instance-1", "1.0.1", 31);
    projection
}

async fn host_snapshot(projection: &InMemoryProjection) -> HostSnapshot {
    let page = projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("snapshot");
    assert_eq!(page.part, 0);
    assert_eq!(page.parts, 1);
    let mut payload = page.payload;
    HostSnapshot::decode(&mut payload).expect("decode snapshot")
}

#[test]
fn status_identity_is_absent_before_the_first_rebuild_and_tracks_the_new_epoch() {
    let projection = InMemoryProjection::new(StateEpoch::new("epoch-1").expect("epoch"), "instance-1");
    let mut identities = projection.subscribe_identity();
    assert!(projection.status().identity.is_none());
    assert!(identities.borrow().is_none());
    projection.set_adapter_identity("adapter-1", "rex-host-a", "instance-1", "1.0.1", 31);
    assert!(!identities.has_changed().expect("initializing"));
    let first = event(adapter_subject(EventKind::AdapterStarted), started());
    projection.apply(&first, 1).expect("initial start");
    assert!(identities.has_changed().expect("started"));
    assert_eq!(*identities.borrow_and_update(), projection.status().identity);
    projection.apply(&first, 2).expect("same identity");
    assert!(!identities.has_changed().expect("unchanged"));
    let epoch = projection.begin_epoch();
    projection.set_adapter_identity_with_server_revision("adapter-1", "rex-host-b", "instance-2", "1.0.2", 32, 34);
    assert!(!identities.has_changed().expect("rebuilding"));
    let replacement = event(
        adapter_subject(EventKind::AdapterStarted),
        event_envelope::Data::AdapterStarted(Box::new(AdapterStarted {
            host_id: Some("rex-host-b".to_owned()),
            rex_instance_id: Some("instance-2".to_owned()),
            rex_version: Some("1.0.2".to_owned()),
            api_revision: Some(32),
            ..AdapterStarted::default()
        })),
    );
    projection.apply(&replacement, 3).expect("replacement start");
    assert!(identities.has_changed().expect("replacement"));
    assert_eq!(*identities.borrow_and_update(), projection.status().identity);
    assert_eq!(
        projection.status(),
        ProjectionStatus {
            connection_generation: None,
            state_epoch: epoch,
            host_revision: HostRevision::new(3),
            state: ProjectionState::Live,
            identity: Some(ProjectionIdentity {
                host_id: "rex-host-b".to_owned(),
                rex_instance_id: "instance-2".to_owned(),
                rex_version: "1.0.2".to_owned(),
                api_revision: 32,
                api_server_revision: 34,
            }),
        }
    );
}

#[tokio::test]
async fn round2_first_zero_revision_view_is_applied_only_once() {
    let projection = projection();
    projection.set_live();
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 1)
        .expect("session");
    for (sequence, name) in [(2, "initial"), (3, "duplicate")] {
        projection
            .apply(
                &event(session_subject(EventKind::SessionViewChanged), view_changed(0, name)),
                sequence,
            )
            .expect("apply view");
    }
    let snapshot = host_snapshot(&projection).await;
    assert_eq!(snapshot.sessions[0].view.as_option(), Some(&view(0, "initial")));
}

#[tokio::test]
async fn round2_snapshot_active_window_tracks_switch_and_close() {
    let projection = projection();
    projection.set_live();
    let other = "window:second";
    let mut initial = view(1, "work");
    initial.windows.push(WindowView {
        window_id: Some(other.to_owned()),
        ..WindowView::default()
    });
    projection
        .apply(
            &event(
                session_subject(EventKind::SessionViewChanged),
                event_envelope::Data::SessionViewChanged(Box::new(SessionViewChanged {
                    view: MessageField::some(initial),
                })),
            ),
            1,
        )
        .expect("initial view");
    let subject = |window: &str, kind| {
        EventSubject::new(
            HostAlias::new("host-a").expect("host"),
            EventTarget::Window {
                session: session_key(),
                window: WindowKey::new(key_part(window)).expect("window"),
            },
            kind,
        )
        .expect("window subject")
    };
    let activate = event(
        subject(other, EventKind::WindowActiveChanged),
        event_envelope::Data::WindowActiveChanged(Box::new(WindowActiveChanged {
            session_id: Some(SESSION_ID.to_owned()),
            active_window_id: Some(other.to_owned()),
            session_revision: Some(2),
        })),
    );
    let close = |window: &str| {
        event(
            subject(window, EventKind::WindowClosed),
            event_envelope::Data::WindowClosed(Box::new(WindowClosed {
                session_id: Some(SESSION_ID.to_owned()),
                window_id: Some(window.to_owned()),
                ..WindowClosed::default()
            })),
        )
    };
    for (seq, change, active, count) in [
        (2, activate, Some(other), 2),
        (3, close(WINDOW_ID), Some(other), 1),
        (4, close(other), None, 0),
    ] {
        projection.apply(&change, seq).expect("apply window change");
        let snapshot = host_snapshot(&projection).await;
        let view = snapshot.sessions[0].view.as_option().expect("session view");
        assert_eq!(view.active_window_id.as_deref(), active);
        assert_eq!(view.windows.len(), count);
    }
}

#[tokio::test]
async fn round2_cached_pages_require_the_original_host_or_session_scope() {
    let projection = InMemoryProjection::with_config(
        StateEpoch::new("epoch-1").expect("epoch"),
        "instance-1",
        ProjectionConfig {
            snapshot_page_bytes: 8,
            ..ProjectionConfig::default()
        },
    );
    projection.set_live();
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 1)
        .expect("session");
    for scope in [None, Some(session_key())] {
        let first = projection
            .snapshot(SnapshotRequest {
                session: scope.clone(),
                ..SnapshotRequest::test_page()
            })
            .await
            .expect("first page");
        assert!(first.parts > 1);
        let next = |session| SnapshotRequest {
            session,
            snapshot_id: Some(first.snapshot_id.clone()),
            part: 1,
            ..SnapshotRequest::test_page()
        };
        for requested in [None, Some(session_key()), Some(SessionKey::new("other").expect("key"))] {
            if requested != scope {
                assert_eq!(
                    projection.snapshot(next(requested)).await,
                    Err(ProjectionError::SnapshotExpired)
                );
            }
        }
        let other = SnapshotRequest {
            principal: SubjectPrincipal::from_tokens("agent", "other-agent").expect("other principal"),
            ..next(scope.clone())
        };
        assert_eq!(projection.snapshot(other).await, Err(ProjectionError::SnapshotExpired));
        let page = projection.snapshot(next(scope)).await.expect("same scope");
        assert_eq!(page.host_revision, first.host_revision);
        assert_eq!(page.sha256, first.sha256);
    }
}

#[tokio::test]
async fn round2_cached_page_stays_pinned_while_live_and_rejects_resync() {
    let projection = projection();
    projection.set_live();
    let first = projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("first page");
    let request = SnapshotRequest {
        snapshot_id: Some(first.snapshot_id.clone()),
        ..SnapshotRequest::test_page()
    };
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 1)
        .expect("session");
    assert_ne!(first.host_revision, projection.host_revision());
    assert_eq!(projection.snapshot(request.clone()).await.expect("pinned page"), first);
    projection.mark_resyncing();
    assert_eq!(projection.snapshot(request).await, Err(ProjectionError::Unavailable));
}

#[tokio::test]
async fn snapshot_reflects_applied_events_and_host_revision() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");
    projection
        .apply(
            &event(session_subject(EventKind::SessionViewChanged), view_changed(5, "work")),
            3,
        )
        .expect("view");
    projection
        .apply(&event(block_subject(EventKind::BlockCreated), block_created()), 4)
        .expect("block");

    assert_eq!(projection.state(), ProjectionState::Live);
    assert_eq!(projection.host_revision(), HostRevision::new(4));
    let snapshot = host_snapshot(&projection).await;
    assert_eq!(snapshot.host_id.as_deref(), Some("rex-host-a"));
    assert_eq!(snapshot.api_revision, Some(31));
    assert_eq!(snapshot.sessions.len(), 1);
    let session = &snapshot.sessions[0];
    assert_eq!(session.session_id.as_deref(), Some(SESSION_ID));
    assert_eq!(session.display_name.as_deref(), Some("work"));
    assert_eq!(session.session_revision, Some(5));
    assert_eq!(session.blocks.len(), 1);
    assert_eq!(
        session.blocks[0].block.as_option().expect("block").block_id.as_deref(),
        Some(BLOCK_ID)
    );
}

#[tokio::test]
async fn review_resync_blocks_session_and_host_snapshots_until_the_required_revision() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    let view_event = |revision| {
        event(
            session_subject(EventKind::SessionViewChanged),
            view_changed(revision, "work"),
        )
    };
    projection.apply(&view_event(5), 2).expect("initial view");
    let notice = |revision| {
        event(
            session_subject(EventKind::SessionResyncRequired),
            event_envelope::Data::SessionResyncRequired(Box::new(SessionResyncRequired {
                session_id: Some(SESSION_ID.to_owned()),
                session_revision: Some(revision),
            })),
        )
    };
    projection.apply(&notice(8), 3).expect("resync");
    let session = || SnapshotRequest {
        session: Some(session_key()),
        ..SnapshotRequest::test_page()
    };
    for request in [session(), SnapshotRequest::test_page()] {
        assert!(matches!(
            projection.snapshot(request).await,
            Err(ProjectionError::Unavailable)
        ));
    }

    projection.apply(&notice(7), 4).expect("older notice");
    projection.apply(&view_event(7), 5).expect("intermediate view");
    assert!(matches!(
        projection.snapshot(session()).await,
        Err(ProjectionError::Unavailable)
    ));

    projection.apply(&view_event(8), 6).expect("current view");
    projection.apply(&notice(8), 7).expect("duplicate notice");
    let page = projection.snapshot(session()).await.expect("fresh session");
    let snapshot = SessionSnapshot::decode(&mut &page.payload[..]).expect("session snapshot");
    assert_eq!(snapshot.session_revision, Some(8));
    assert_eq!(host_snapshot(&projection).await.sessions, vec![snapshot]);
}

#[tokio::test]
async fn out_of_order_views_do_not_replace_a_newer_revision() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");
    projection
        .apply(
            &event(session_subject(EventKind::SessionViewChanged), view_changed(5, "new")),
            3,
        )
        .expect("new view");
    projection
        .apply(
            &event(session_subject(EventKind::SessionViewChanged), view_changed(4, "stale")),
            4,
        )
        .expect("stale view");

    assert_eq!(projection.host_revision(), HostRevision::new(4));
    let snapshot = host_snapshot(&projection).await;
    let session = &snapshot.sessions[0];
    assert_eq!(session.session_revision, Some(5));
    assert_eq!(session.display_name.as_deref(), Some("new"));
}

#[tokio::test]
async fn program_status_root_child_removal_and_process_exit_are_tracked() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");
    projection
        .apply(&event(block_subject(EventKind::BlockCreated), block_created()), 3)
        .expect("block");
    projection
        .apply(
            &event(
                block_subject(EventKind::ProgramStatusChanged),
                program_status("", true, "working", "root"),
            ),
            4,
        )
        .expect("root");
    projection
        .apply(
            &event(
                block_subject(EventKind::ProgramStatusChanged),
                program_status("child-1", false, "blocked", "child"),
            ),
            5,
        )
        .expect("child");
    projection
        .apply(
            &event(
                block_subject(EventKind::ChildExited),
                event_envelope::Data::ChildExited(Box::new(ChildExited {
                    session_id: Some(SESSION_ID.to_owned()),
                    block_id: Some(BLOCK_ID.to_owned()),
                    exit_code: Some(0),
                    error: None,
                })),
            ),
            6,
        )
        .expect("exit");

    let snapshot = host_snapshot(&projection).await;
    let block = &snapshot.sessions[0].blocks[0];
    assert_eq!(block.program_status.len(), 2, "records survive process exit");
    assert!(block.program_status.iter().any(|record| record.root == Some(true)));
    assert!(
        block
            .program_status
            .iter()
            .any(|record| record.record_id.as_deref() == Some("child-1"))
    );

    projection
        .apply(
            &event(block_subject(EventKind::ProgramStatusRemoved), status_removed("")),
            7,
        )
        .expect("remove root");
    let snapshot = host_snapshot(&projection).await;
    let block = &snapshot.sessions[0].blocks[0];
    assert_eq!(block.program_status.len(), 1);
    assert_eq!(block.program_status[0].record_id.as_deref(), Some("child-1"));

    projection
        .apply(
            &event(
                block_subject(EventKind::ProgramStatusRemoved),
                status_removed("child-1"),
            ),
            8,
        )
        .expect("remove child");
    let snapshot = host_snapshot(&projection).await;
    assert!(snapshot.sessions[0].blocks[0].program_status.is_empty());
}

#[tokio::test]
async fn snapshot_pages_reassemble_to_the_declared_hash() {
    let projection = InMemoryProjection::with_config(
        StateEpoch::new("epoch-1").expect("epoch"),
        "instance-1",
        ProjectionConfig {
            snapshot_page_bytes: 32,
            snapshot_ttl: Duration::from_secs(60),
        },
    );
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");
    projection
        .apply(&event(block_subject(EventKind::BlockCreated), block_created()), 3)
        .expect("block");

    let first = projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("first page");
    assert!(first.parts > 1, "small pages must split the snapshot");
    let mut payload = first.payload.to_vec();
    for part in 1..first.parts {
        let page = projection
            .snapshot(SnapshotRequest {
                snapshot_id: Some(first.snapshot_id.clone()),
                part,
                ..SnapshotRequest::test_page()
            })
            .await
            .expect("page");
        assert_eq!(page.parts, first.parts);
        assert_eq!(page.sha256, first.sha256);
        assert_eq!(page.host_revision, first.host_revision);
        payload.extend_from_slice(&page.payload);
    }
    assert_eq!(hex::encode(Sha256::digest(&payload)), first.sha256);
    let mut bytes = Bytes::from(payload);
    let decoded = HostSnapshot::decode(&mut bytes).expect("decode");
    assert_eq!(decoded.sessions.len(), 1);
}

#[tokio::test]
async fn session_snapshots_are_scoped_and_missing_sessions_are_rejected() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");

    let page = projection
        .snapshot(SnapshotRequest {
            session: Some(session_key()),
            ..SnapshotRequest::test_page()
        })
        .await
        .expect("session snapshot");
    let mut payload = page.payload;
    let session = SessionSnapshot::decode(&mut payload).expect("decode");
    assert_eq!(session.session_id.as_deref(), Some(SESSION_ID));

    assert!(matches!(
        projection
            .snapshot(SnapshotRequest {
                session: Some(SessionKey::new("missing").expect("key")),
                ..SnapshotRequest::test_page()
            })
            .await,
        Err(ProjectionError::SessionNotFound(_))
    ));
}

#[tokio::test]
async fn expired_snapshots_are_rejected() {
    let projection = InMemoryProjection::with_config(
        StateEpoch::new("epoch-1").expect("epoch"),
        "instance-1",
        ProjectionConfig {
            snapshot_page_bytes: 1024,
            snapshot_ttl: Duration::ZERO,
        },
    );
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    let first = projection.snapshot(SnapshotRequest::test_page()).await.expect("first");
    assert!(matches!(
        projection
            .snapshot(SnapshotRequest {
                snapshot_id: Some(first.snapshot_id.clone()),
                ..SnapshotRequest::test_page()
            })
            .await,
        Err(ProjectionError::SnapshotExpired)
    ));
}

#[tokio::test]
async fn a_new_epoch_clears_state_and_forces_a_fresh_snapshot() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");
    let previous = projection.state_epoch();

    let next = projection.begin_epoch();

    assert_ne!(previous, next);
    assert_eq!(projection.state(), ProjectionState::Rebuilding);
    assert_eq!(projection.host_revision(), HostRevision::ZERO);
    assert!(projection.session_ids().is_empty());
    assert!(matches!(
        projection.snapshot(SnapshotRequest::test_page()).await,
        Err(ProjectionError::Unavailable)
    ));
}

#[tokio::test]
async fn a_reset_event_changes_lineage_and_started_marks_it_live() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    projection
        .apply(&event(session_subject(EventKind::SessionCreated), session_created()), 2)
        .expect("session");

    projection
        .apply(
            &event(
                adapter_subject(EventKind::AdapterStateReset),
                event_envelope::Data::AdapterStateReset(Box::new(AdapterStateReset {
                    state_epoch: Some("epoch-2".to_owned()),
                    reason: Some("rex_reconnect".to_owned()),
                    snapshot_required: Some(true),
                })),
            ),
            3,
        )
        .expect("reset");
    assert_eq!(projection.state_epoch().as_str(), "epoch-2");
    assert_eq!(projection.state(), ProjectionState::Rebuilding);
    assert!(projection.session_ids().is_empty());

    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 4)
        .expect("started");
    assert_eq!(projection.state(), ProjectionState::Live);
    assert_eq!(projection.host_revision(), HostRevision::new(4));
}

#[tokio::test]
async fn snapshot_cache_is_bounded() {
    let projection = projection();
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    let mut last = None;
    for _ in 0..500 {
        last = Some(
            projection
                .snapshot(SnapshotRequest::test_page())
                .await
                .expect("snapshot"),
        );
    }
    assert!(projection.snapshots.lock().expect("cache").len() <= 64);

    let last = last.expect("last snapshot");
    projection
        .snapshot(SnapshotRequest {
            snapshot_id: Some(last.snapshot_id),
            ..SnapshotRequest::test_page()
        })
        .await
        .expect("the newest snapshot stays readable");
}

#[tokio::test]
async fn snapshot_cache_evicts_expired_entries() {
    let projection = InMemoryProjection::with_config(
        StateEpoch::new("epoch-1").expect("epoch"),
        "instance-1",
        ProjectionConfig {
            snapshot_page_bytes: 1024,
            snapshot_ttl: Duration::ZERO,
        },
    );
    projection
        .apply(&event(adapter_subject(EventKind::AdapterStarted), started()), 1)
        .expect("started");
    for _ in 0..3 {
        projection
            .snapshot(SnapshotRequest::test_page())
            .await
            .expect("snapshot");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(projection.snapshots.lock().expect("cache").len(), 1);
}
