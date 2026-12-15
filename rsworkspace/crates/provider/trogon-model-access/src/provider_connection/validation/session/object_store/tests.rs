use async_nats::jetstream::object_store::{Config as ObjectConfig, ObjectStore};
use nkeys::KeyPair;
use tokio::io::AsyncReadExt;
use trogon_nats::test_support::JetStreamTestServer;

use super::super::{ATTESTATION_TIMEOUT, SessionRouteError, read_attestation};
use super::*;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn key(namespace: &str, id: &str) -> SessionKey {
    SessionKey::new(NatsToken::new(namespace).unwrap(), id).unwrap()
}

fn locator(value: &str) -> wire::StorageLocator {
    wire::StorageLocator { value: value.into() }
}

async fn create_store(js: &Context, bucket: &str) -> ObjectStore {
    js.create_object_store(ObjectConfig {
        bucket: bucket.into(),
        ..Default::default()
    })
    .await
    .unwrap()
}

async fn bind(js: &Context, account: &TenantAccount) -> io::Result<JetStreamReadyEvidenceReader> {
    JetStreamReadyEvidenceReader::bind(
        js,
        ClaimBucket::new("READY").unwrap(),
        account.clone(),
        NatsToken::new("workspace").unwrap(),
    )
    .await
}

#[tokio::test]
async fn real_object_store_reads_only_the_scoped_original_attestation() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let account = tenant();
    assert!(bind(&js, &account).await.is_err());
    assert!(js.get_stream("OBJ_READY").await.is_err());
    let store = create_store(&js, "READY").await;
    let reader = bind(&js, &account).await.unwrap();
    let session = key("workspace", "session");
    let location = locator("https://example.invalid/../other.*.>/claim");
    let name = ready_evidence_object_name(&reader.bucket, &account, &session, "attempt", &location).unwrap();
    assert!(
        name.strip_prefix("ready-v1-")
            .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    );
    assert_ne!(
        name,
        ready_evidence_object_name(
            &ClaimBucket::new("OTHER").unwrap(),
            &account,
            &session,
            "attempt",
            &location
        )
        .unwrap()
    );
    let original = vec![5u8; MAX_ATTESTATION_BYTES];
    let expected = Sha256::digest(&original);
    let (first, second) = original.split_at(MAX_ATTESTATION_BYTES / 2);
    let info = store.put(name.as_str(), &mut first.chain(second)).await.unwrap();
    assert_eq!(info.chunks, 2);
    let read = || {
        read_attestation(
            &reader,
            &account,
            &session,
            "attempt",
            &location,
            ATTESTATION_TIMEOUT,
            |body| Sha256::digest(body) == expected,
        )
    };
    assert!(read().await.unwrap() == original);
    for (other_account, other_key, attempt, other_location) in [
        (&tenant(), &session, "attempt", &location),
        (&account, &key("other", "session"), "attempt", &location),
        (&account, &key("workspace", "other"), "attempt", &location),
        (&account, &session, "other", &location),
        (&account, &session, "attempt", &locator("other")),
    ] {
        let other_name =
            ready_evidence_object_name(&reader.bucket, other_account, other_key, attempt, other_location).unwrap();
        assert_ne!(name, other_name);
        assert!(
            reader
                .open(other_account, other_key, attempt, other_location)
                .await
                .unwrap()
                .is_none()
        );
    }
    store.put(name.as_str(), &mut b"altered".as_slice()).await.unwrap();
    assert!(matches!(read().await, Err(SessionRouteError::Attestation)));
    store.delete(&name).await.unwrap();
    assert!(
        reader
            .open(&account, &session, "attempt", &location)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn object_and_bucket_links_never_redirect_the_reader() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let store = create_store(&js, "READY").await;
    let other = create_store(&js, "OTHER").await;
    let account = tenant();
    let reader = bind(&js, &account).await.unwrap();
    let session = key("workspace", "session");
    for (target, source) in [("local", &store), ("remote", &other), ("bucket", &other)] {
        let location = locator(target);
        let name = ready_evidence_object_name(&reader.bucket, &account, &session, "attempt", &location).unwrap();
        if target == "bucket" {
            store.add_bucket_link(&name, "OTHER").await.unwrap();
        } else {
            let info = source.put("target", &mut b"original".as_slice()).await.unwrap();
            store.add_link(&name, &info).await.unwrap();
        }
        assert!(reader.open(&account, &session, "attempt", &location).await.is_err());
    }
}

#[tokio::test]
async fn reject_changed_metadata_invalid_objects_extra_chunks_and_recreated_buckets() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let store = create_store(&js, "READY").await;
    let account = tenant();
    let reader = bind(&js, &account).await.unwrap();
    let session = key("workspace", "session");
    let location = locator("claim");
    let name = ready_evidence_object_name(&reader.bucket, &account, &session, "attempt", &location).unwrap();
    let info = store.put(name.as_str(), &mut b"original".as_slice()).await.unwrap();
    let subject = metadata_subject(&reader.bucket, &name);
    let pinned = reader.stream.get_last_raw_message_by_subject(&subject).await.unwrap();
    let publish = |info: &ObjectInfo| {
        let body = serde_json::to_vec(info).unwrap();
        let subject = subject.clone();
        let js = &js;
        async move { js.publish(subject, body.into()).await.unwrap().await.unwrap() }
    };
    let open = || reader.open(&account, &session, "attempt", &location);
    // Keep the original chunks intact and even reuse the exact metadata bytes.
    publish(&info).await;
    assert!(reader.read_pinned(&name, pinned).await.is_err());
    assert!(open().await.unwrap().is_some());
    for mutation in 0..8 {
        let mut altered = info.clone();
        match mutation {
            0 => altered.bucket = "OTHER".into(),
            1 => altered.name = "other".into(),
            2 => altered.nuid = "*".into(),
            3 => altered.digest = None,
            4 => altered.digest = Some(format!("SHA-256={}", URL_SAFE.encode(Sha256::digest(b"tampered")))),
            5 => altered.size = MAX_ATTESTATION_BYTES + 1,
            6 => altered.size -= 1,
            _ => altered.chunks += 1,
        }
        publish(&altered).await;
        assert!(open().await.is_err(), "mutation {mutation}");
    }
    publish(&info).await;
    js.publish(format!("$O.READY.C.{}", info.nuid), "extra".into())
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(open().await.is_err());
    js.delete_stream("OBJ_READY").await.unwrap();
    let replaced = create_store(&js, "READY").await;
    replaced.put(name.as_str(), &mut b"original".as_slice()).await.unwrap();
    assert!(open().await.is_err());
}

#[tokio::test]
async fn publisher_returns_scoped_claims_over_original_bytes_without_replacing_prior_evidence() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let account = tenant();
    let writer = || {
        JetStreamReadyEvidencePublisher::bind(
            &js,
            ClaimBucket::new("READY").unwrap(),
            account.clone(),
            NatsToken::new("workspace").unwrap(),
        )
    };
    assert!(writer().await.is_err());
    assert!(js.get_stream("OBJ_READY").await.is_err());
    let _store = create_store(&js, "READY").await;
    let publisher = writer().await.unwrap();
    let reader = bind(&js, &account).await.unwrap();
    let session = key("workspace", "session");
    let bytes = vec![0xab; MAX_ATTESTATION_BYTES];
    let first = publisher.publish(&account, &session, "attempt", &bytes).await.unwrap();
    let second = publisher
        .publish(&account, &session, "attempt", b"replacement")
        .await
        .unwrap();
    assert_ne!(first.storage_ref.value, second.storage_ref.value);
    assert_eq!(first.digest.algorithm, "sha256");
    assert_eq!(first.digest.value, Sha256::digest(&bytes).to_vec());
    let read = reader
        .open(&account, &session, "attempt", &first.storage_ref)
        .await
        .unwrap()
        .unwrap();
    assert!(read.into_inner() == bytes);
    assert!(
        reader
            .open(&account, &session, "other", &first.storage_ref)
            .await
            .unwrap()
            .is_none()
    );
    let read = reader
        .open(&account, &session, "attempt", &second.storage_ref)
        .await
        .unwrap()
        .unwrap();
    assert!(read.into_inner() == b"replacement");
}

#[tokio::test]
async fn publisher_rejects_wrong_scope_size_and_replaced_bucket_before_writing() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let _store = create_store(&js, "READY").await;
    let account = tenant();
    let session = key("workspace", "session");
    let publisher = JetStreamReadyEvidencePublisher::bind(
        &js,
        ClaimBucket::new("READY").unwrap(),
        account.clone(),
        NatsToken::new("workspace").unwrap(),
    )
    .await
    .unwrap();
    let large = vec![0; MAX_ATTESTATION_BYTES + 1];
    for (owner, key, attempt, body) in [
        (&tenant(), &session, "attempt", b"original".as_slice()),
        (&account, &key("other", "session"), "attempt", b"original"),
        (&account, &session, "bad.attempt", b"original"),
        (&account, &session, "attempt", b""),
        (&account, &session, "attempt", &large),
    ] {
        assert!(publisher.publish(owner, key, attempt, body).await.is_err());
    }
    assert_eq!(
        js.get_stream("OBJ_READY").await.unwrap().cached_info().state.messages,
        0
    );
    js.delete_stream("OBJ_READY").await.unwrap();
    let _new_store = create_store(&js, "READY").await;
    assert!(
        publisher
            .publish(&account, &session, "attempt", b"original")
            .await
            .is_err()
    );
    assert_eq!(
        js.get_stream("OBJ_READY").await.unwrap().cached_info().state.messages,
        0
    );
}
