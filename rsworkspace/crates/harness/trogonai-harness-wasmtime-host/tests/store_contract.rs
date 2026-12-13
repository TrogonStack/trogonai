//! One `session-store` contract, held to by every backend a guest may meet.
//!
//! A guest resumes the same durable state whether its host wired the
//! in-memory slot or the native `~/.trogonai-agent` store, so the two must answer the
//! same way to the same commit: the same admission of records, the same
//! revision shape, the same conflicts, and the same view after a removal.
//! Each scenario below runs once per backend. Only what genuinely differs is
//! tested against a single backend, and the test says why.
//!
//! The native store re-encodes what it admits (it settles a usage ledger
//! into a record that arrived without one), so the contract is that the
//! record read back *is the same session*, not that it is the same bytes.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use sha2::Digest as _;
use std::collections::BTreeMap;
use support::{durable_session, native_session_store, native_session_store_in, session_home};
use trogonai_harness_session::durable_state::{DecodeLimits, DurableSessionState};
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::session_envelope::{decode_session_envelope, encode_session_envelope};
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_types::ContentHash;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ImageAttachment, UserTurn};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError;
use trogonai_harness_wasmtime_host::{InMemorySessionBackend, NativeSessionBackend, SessionBackend, StoreScope};

fn session(bytes: &[u8]) -> DurableSessionState {
    decode_state(
        std::str::from_utf8(bytes).expect("a stored session is text"),
        DecodeLimits::default(),
    )
    .expect("a stored session decodes")
}

fn assert_same_session(loaded: &[u8], committed: &[u8], context: &str) {
    let (loaded, committed) = (session(loaded), session(committed));
    assert_eq!(loaded.id, committed.id, "{context}");
    assert_eq!(loaded.updated_at, committed.updated_at, "{context}");
    assert_eq!(loaded.history, committed.history, "{context}");
}

fn backends() -> Vec<(&'static str, Arc<dyn SessionBackend>)> {
    vec![
        ("in-memory", Arc::new(InMemorySessionBackend::new())),
        ("native", Arc::new(NativeSessionBackend::new(native_session_store()))),
    ]
}

fn scope() -> StoreScope {
    StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("valid workspace"))
}

#[tokio::test]
async fn a_new_session_is_created_once_and_read_back_with_its_revision() {
    for (name, backend) in backends() {
        let scope = scope();
        let (id, bytes) = durable_session("fresh", 10);
        let id = id.as_str().to_owned();
        assert!(
            backend.session_load(&scope, id.clone()).await.expect(name).is_none(),
            "{name}: nothing is stored yet"
        );

        let revision = backend
            .session_commit(&scope, id.clone(), bytes.clone(), None)
            .await
            .unwrap_or_else(|error| panic!("{name}: first commit {error:?}"));
        assert_eq!(revision.len(), 32, "{name}: a revision is a content hash");

        let loaded = backend
            .session_load(&scope, id.clone())
            .await
            .expect(name)
            .unwrap_or_else(|| panic!("{name}: the session is stored"));
        assert_eq!(loaded.revision, revision, "{name}");
        assert_same_session(
            &loaded.value,
            &bytes,
            &format!("{name}: the session comes back as committed"),
        );

        assert_eq!(
            backend.session_commit(&scope, id.clone(), bytes, None).await,
            Err(SessionError::RevisionConflict),
            "{name}: creating a session that exists is a conflict"
        );
        let listed = backend.session_list(&scope).await.expect(name);
        let entry = listed
            .iter()
            .find(|session| session.id == id)
            .unwrap_or_else(|| panic!("{name}: the session is listed"));
        assert_eq!(
            entry.updated_at_ms, 10,
            "{name}: the listing reports when the record says it was written"
        );
    }
}

#[tokio::test]
async fn only_the_revision_last_read_may_be_replaced() {
    for (name, backend) in backends() {
        let scope = scope();
        let (id, first) = durable_session("edited", 10);
        let (_, second) = durable_session("edited", 20);
        let (_, third) = durable_session("edited", 30);
        let id = id.as_str().to_owned();
        let first_revision = backend
            .session_commit(&scope, id.clone(), first, None)
            .await
            .expect(name);

        let second_revision = backend
            .session_commit(&scope, id.clone(), second.clone(), Some(first_revision.clone()))
            .await
            .unwrap_or_else(|error| panic!("{name}: replacing the current revision {error:?}"));
        assert_ne!(second_revision, first_revision, "{name}");

        assert_eq!(
            backend
                .session_commit(&scope, id.clone(), third.clone(), Some(first_revision))
                .await,
            Err(SessionError::RevisionConflict),
            "{name}: a stale revision is a conflict"
        );
        assert_eq!(
            backend
                .session_commit(&scope, id.clone(), third, Some(b"not-a-revision".to_vec()))
                .await,
            Err(SessionError::InvalidRecord),
            "{name}: a revision this store never issued is an invalid record"
        );
        let loaded = backend
            .session_load(&scope, id)
            .await
            .expect(name)
            .expect("the session is stored");
        assert_same_session(
            &loaded.value,
            &second,
            &format!("{name}: the losing commits changed nothing"),
        );
        assert_eq!(loaded.revision, second_revision, "{name}");
    }
}

#[tokio::test]
async fn a_record_that_is_not_a_durable_session_for_its_id_is_refused() {
    for (name, backend) in backends() {
        let scope = scope();
        let (_, other) = durable_session("someone-else", 10);
        for (case, id, value) in [
            ("not utf-8", "malformed", vec![0xff, 0xfe, 0xfd]),
            ("not json", "malformed", b"state".to_vec()),
            (
                "json but not a session",
                "malformed",
                b"{\"id\":\"malformed\"}".to_vec(),
            ),
            ("a session under another id", "malformed", other),
        ] {
            assert_eq!(
                backend.session_commit(&scope, id.to_owned(), value, None).await,
                Err(SessionError::InvalidRecord),
                "{name}: {case}"
            );
        }
        assert!(
            backend
                .session_load(&scope, "malformed".to_owned())
                .await
                .expect(name)
                .is_none(),
            "{name}: a refused record was not stored"
        );
    }
}

#[tokio::test]
async fn an_identifier_that_is_not_a_session_id_is_refused_everywhere() {
    for (name, backend) in backends() {
        let scope = scope();
        for id in ["", "../escape", "with/slash", "has space"] {
            let (_, bytes) = durable_session("valid", 10);
            assert!(
                matches!(
                    backend.session_load(&scope, id.to_owned()).await,
                    Err(SessionError::InvalidRecord)
                ),
                "{name}: load {id:?}"
            );
            assert_eq!(
                backend.session_commit(&scope, id.to_owned(), bytes, None).await,
                Err(SessionError::InvalidRecord),
                "{name}: commit {id:?}"
            );
            assert_eq!(
                backend.session_remove(&scope, id.to_owned()).await,
                Err(SessionError::InvalidRecord),
                "{name}: remove {id:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_record_past_the_session_limit_is_too_large_before_it_is_read() {
    for (name, backend) in backends() {
        let scope = scope();
        let (id, mut bytes) = durable_session("huge", 10);
        bytes.resize(MAX_SESSION_BYTES + 1, b' ');
        assert_eq!(
            backend
                .session_commit(&scope, id.as_str().to_owned(), bytes, None)
                .await,
            Err(SessionError::TooLarge),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_removed_session_is_gone_and_removing_it_again_is_fine() {
    for (name, backend) in backends() {
        let scope = scope();
        let (id, bytes) = durable_session("doomed", 10);
        let id = id.as_str().to_owned();
        backend
            .session_commit(&scope, id.clone(), bytes.clone(), None)
            .await
            .expect(name);

        backend.session_remove(&scope, id.clone()).await.expect(name);
        assert!(
            backend.session_load(&scope, id.clone()).await.expect(name).is_none(),
            "{name}: removed"
        );
        assert!(
            !backend
                .session_list(&scope)
                .await
                .expect(name)
                .iter()
                .any(|session| session.id == id),
            "{name}: no longer listed"
        );
        backend
            .session_remove(&scope, id.clone())
            .await
            .unwrap_or_else(|error| panic!("{name}: removing an absent session {error:?}"));

        backend
            .session_commit(&scope, id, bytes, None)
            .await
            .unwrap_or_else(|error| panic!("{name}: a removed id can be created again {error:?}"));
    }
}

/// Restart is native-only by construction: the in-memory slot is documented
/// to outlive nothing, so there is no second process for it to be read from.
#[tokio::test]
async fn the_native_store_hands_a_restarted_host_the_same_revision() {
    let home = session_home();
    let scope = scope();
    let (id, bytes) = durable_session("durable", 10);
    let id = id.as_str().to_owned();
    let revision = {
        let before = NativeSessionBackend::new(native_session_store_in(&home));
        before
            .session_commit(&scope, id.clone(), bytes.clone(), None)
            .await
            .expect("commit before the restart")
    };

    let after = NativeSessionBackend::new(native_session_store_in(&home));
    let loaded = after
        .session_load(&scope, id.clone())
        .await
        .expect("load after the restart")
        .expect("the session survived");
    assert_eq!(loaded.revision, revision);
    assert_same_session(&loaded.value, &bytes, "the same session after the restart");

    let (_, next) = durable_session("durable", 20);
    after
        .session_commit(&scope, id, next, Some(revision))
        .await
        .expect("the revision from before the restart still names the current state");
}

fn empty_image_envelope(state: &[u8]) -> Vec<u8> {
    serde_json::json!({
        "state": std::str::from_utf8(state).expect("durable state text"),
        "images": {},
    })
    .to_string()
    .into_bytes()
}

#[tokio::test]
async fn native_empty_image_envelopes_reopen_and_share_raw_record_cas() {
    let home = session_home();
    let scope = scope();
    let (id, first) = durable_session("enveloped", 10);
    let id = id.as_str().to_owned();
    let revision = NativeSessionBackend::new(native_session_store_in(&home))
        .session_commit(&scope, id.clone(), empty_image_envelope(&first), None)
        .await
        .expect("the guest's empty-image envelope commits");
    let reopened = NativeSessionBackend::new(native_session_store_in(&home));
    let loaded = reopened.session_load(&scope, id.clone()).await.unwrap().unwrap();
    assert_eq!(loaded.revision, revision);
    assert_same_session(&loaded.value, &first, "reopened envelope");
    let (_, second) = durable_session("enveloped", 20);
    let winning = reopened
        .session_commit(&scope, id.clone(), second.clone(), Some(revision.clone()))
        .await
        .expect("bare state updates the envelope's native revision");
    let (_, third) = durable_session("enveloped", 30);
    assert_eq!(
        reopened
            .session_commit(&scope, id.clone(), empty_image_envelope(&third), Some(revision))
            .await,
        Err(SessionError::RevisionConflict)
    );
    let after_stale = reopened.session_load(&scope, id.clone()).await.unwrap().unwrap();
    assert_eq!(after_stale.revision, winning);
    assert_same_session(&after_stale.value, &second, "stale envelope leaves winner intact");
    let final_revision = reopened
        .session_commit(&scope, id.clone(), empty_image_envelope(&third), Some(winning))
        .await
        .expect("empty envelope updates a bare record");
    drop(reopened);
    let final_record = NativeSessionBackend::new(native_session_store_in(&home))
        .session_load(&scope, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_record.revision, final_revision);
    assert_same_session(&final_record.value, &third, "second reopen");
}

#[tokio::test]
async fn unsupported_native_envelopes_never_create_or_replace_a_session() {
    let backend = NativeSessionBackend::new(native_session_store());
    let scope = scope();
    let (id, first) = durable_session("unsupported-envelope", 10);
    let id = id.as_str().to_owned();
    let text = std::str::from_utf8(&first).unwrap();
    let digest: String = sha2::Sha256::digest(b"image")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let (_, other_id) = durable_session("different-session", 10);
    let mut foreign_workspace: serde_json::Value = serde_json::from_slice(&first).unwrap();
    foreign_workspace["workspace_root"] = serde_json::json!("/other-workspace");
    let candidates = [
        serde_json::json!({"state":"not durable state","images":{}}),
        serde_json::json!({"state":std::str::from_utf8(&other_id).unwrap(),"images":{}}),
        serde_json::json!({"state":foreign_workspace.to_string(),"images":{}}),
        serde_json::json!({"state":text,"images":{digest.clone():"aW1hZ2U="}}),
        serde_json::json!({"state":text,"images":{digest.clone():null}}),
        serde_json::json!({"state":text,"images":{digest:"!invalid-base64!"}}),
        serde_json::json!({"state":text,"images":{"bad-digest":"aW1hZ2U="}}),
        serde_json::json!({"state":text,"images":null}),
        serde_json::json!({"state":text,"images":[]}),
        serde_json::json!({"state":text}),
        serde_json::json!({"state":text,"images":{},"unsupported":true}),
    ];
    for candidate in &candidates {
        assert_eq!(
            backend
                .session_commit(&scope, id.clone(), candidate.to_string().into_bytes(), None)
                .await,
            Err(SessionError::InvalidRecord)
        );
        assert!(backend.session_list(&scope).await.unwrap().is_empty());
        assert!(backend.session_load(&scope, id.clone()).await.unwrap().is_none());
    }
    let revision = backend
        .session_commit(&scope, id.clone(), first.clone(), None)
        .await
        .unwrap();
    let original = backend.session_load(&scope, id.clone()).await.unwrap().unwrap();
    for candidate in candidates {
        assert_eq!(
            backend
                .session_commit(
                    &scope,
                    id.clone(),
                    candidate.to_string().into_bytes(),
                    Some(revision.clone())
                )
                .await,
            Err(SessionError::InvalidRecord)
        );
        let unchanged = backend.session_load(&scope, id.clone()).await.unwrap().unwrap();
        assert_eq!(unchanged.revision, original.revision);
        assert_eq!(unchanged.value, original.value);
    }
    backend
        .session_commit(&scope, id, empty_image_envelope(&first), Some(revision))
        .await
        .expect("refused envelopes leave the native store usable");
}

#[tokio::test]
async fn native_image_envelope_preserves_bytes_and_dropped_notices_on_reopen() {
    let home = session_home();
    let scope = scope();
    let (id, state) = durable_session("image-envelope", 10);
    let bytes = trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )
    .unwrap();
    let digest = ContentHash::of(&bytes).to_string();
    let dropped = ContentHash::of(b"explicitly dropped").to_string();
    let mut durable = session(&state);
    let mut user = UserTurn::new("inspect these images");
    user.images = vec![
        ImageAttachment {
            id: 1,
            path: "unopened.png".into(),
            media_type: "image/png".into(),
            snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
            snapshot_sha256: Some(digest.clone()),
        },
        ImageAttachment {
            id: 2,
            path: "unopened-missing.png".into(),
            media_type: "image/png".into(),
            snapshot_path: Some(format!("images/image-2-{}.bin", &dropped[..16])),
            snapshot_sha256: Some(dropped.clone()),
        },
    ];
    durable.history = trogonai_harness_session::durable_state::DurableHistory::new(vec![HistoryTurn::from(
        AssistantHistoryTurn::new(user, "inspected"),
    )]);
    let mut state = String::new();
    trogonai_harness_session::durable_state_codec::encode_state(&mut state, &durable).unwrap();
    let state = state.into_bytes();
    let images = BTreeMap::from([(digest.clone(), bytes.clone())]);
    let envelope = encode_session_envelope(
        std::str::from_utf8(&state).unwrap(),
        &images,
        std::slice::from_ref(&dropped),
    );
    let backend = NativeSessionBackend::new(native_session_store_in(&home));
    let revision = backend
        .session_commit(&scope, id.to_string(), envelope.into_bytes(), None)
        .await
        .expect("valid image envelope commits");
    drop(backend);
    let reopened = NativeSessionBackend::new(native_session_store_in(&home));
    let loaded = reopened.session_load(&scope, id.to_string()).await.unwrap().unwrap();
    assert_eq!(loaded.revision, revision);
    let (restored, restored_images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value).unwrap());
    assert_same_session(restored.as_bytes(), &state, "image envelope reopen");
    assert_eq!(restored_images, images);
    assert_eq!(ContentHash::of(&restored_images[&digest]).to_string(), digest);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, dropped);
    let tombstone = encode_session_envelope(
        std::str::from_utf8(&state).unwrap(),
        &BTreeMap::new(),
        &[digest.clone(), dropped.clone()],
    )
    .into_bytes();
    let next = reopened
        .session_commit(&scope, id.to_string(), tombstone.clone(), Some(revision.clone()))
        .await
        .unwrap();
    assert_ne!(next, revision, "availability changes revise identical state");
    assert_eq!(
        reopened
            .session_commit(&scope, id.to_string(), tombstone, Some(revision))
            .await,
        Err(SessionError::RevisionConflict)
    );
    let loaded = reopened.session_load(&scope, id.to_string()).await.unwrap().unwrap();
    assert_eq!(loaded.revision, next);
    let (_, images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value).unwrap());
    assert!(images.is_empty());
    assert_eq!(notices.len(), 2);
    let raw_store = native_session_store_in(&home);
    let raw = raw_store.load_encoded(&id).await.unwrap().unwrap();
    raw_store.commit_encoded(&state, Some(&raw.revision)).await.unwrap();
    let raw_loaded = reopened.session_load(&scope, id.to_string()).await.unwrap().unwrap();
    assert_ne!(raw_loaded.revision, next, "raw replacement invalidates component token");
    let (_, images, notices) = decode_session_envelope(std::str::from_utf8(&raw_loaded.value).unwrap());
    assert!(images.is_empty(), "raw edits cannot resurrect old payloads");
    assert_eq!(notices.len(), 2);
    let before = raw_loaded;
    for path in ["../escape", "/outside/image.bin"] {
        let mut invalid_state = durable.clone();
        invalid_state.history.turns_mut()[0].user_mut().unwrap().images[0].snapshot_path = Some(path.into());
        let mut encoded = String::new();
        trogonai_harness_session::durable_state_codec::encode_state(&mut encoded, &invalid_state).unwrap();
        let value =
            encode_session_envelope(&encoded, &BTreeMap::from([(digest.clone(), bytes.clone())]), &[]).into_bytes();
        assert_eq!(
            reopened
                .session_commit(&scope, id.to_string(), value, Some(before.revision.clone()))
                .await,
            Err(SessionError::InvalidRecord)
        );
    }
    for (payload, expected_error) in [
        (b"not an image".to_vec(), SessionError::InvalidRecord),
        (vec![0; MAX_SESSION_BYTES], SessionError::TooLarge),
    ] {
        let hash = ContentHash::of(&payload).to_string();
        let mut invalid_state = durable.clone();
        let attachment = &mut invalid_state.history.turns_mut()[0].user_mut().unwrap().images[0];
        attachment.snapshot_sha256 = Some(hash.clone());
        attachment.snapshot_path = Some(format!("images/image-1-{}.bin", &hash[..16]));
        let mut encoded = String::new();
        trogonai_harness_session::durable_state_codec::encode_state(&mut encoded, &invalid_state).unwrap();
        let value = encode_session_envelope(&encoded, &BTreeMap::from([(hash, payload)]), &[]).into_bytes();
        assert_eq!(
            reopened
                .session_commit(&scope, id.to_string(), value, Some(before.revision.clone()))
                .await,
            Err(expected_error)
        );
    }

    let wrong = BTreeMap::from([(digest.clone(), b"wrong digest".to_vec())]);
    let invalid_bytes = encode_session_envelope(std::str::from_utf8(&state).unwrap(), &wrong, &[]).into_bytes();
    assert_eq!(
        reopened
            .session_commit(&scope, id.to_string(), invalid_bytes, Some(before.revision.clone()))
            .await,
        Err(SessionError::InvalidRecord)
    );
    assert_eq!(
        reopened
            .session_load(&scope, id.to_string())
            .await
            .unwrap()
            .unwrap()
            .revision,
        before.revision
    );
}
