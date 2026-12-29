use std::num::NonZeroU32;

use trogon_decider_runtime::CommandError;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_peer::{
    BatchId, CallerId, CollaborationRef, EnrollmentIdentity, IdempotencyKey, InstallationId, MessageError,
    NativeSessionId, PeerId, SealedContentRef, TenantId, TrustedPeerOwner,
};
use trogon_peer_nats::{PeerVault, PeerVaultError};
use trogon_peer_service::{
    ContentBinding, ContentOpen, ContentSeal, ManagedPeerPolicy, MessageText, PeerAccess, PeerApplication,
    PeerApplicationError, PeerOperation, PeerPortError, PreparedPresentation, PresentationInsert, PresentationKey,
    PresentationOrphan, PresentationRead, test_support::Fixture,
};
use trogonai_proto::peers::v1alpha1 as proto;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const MASTER: [u8; 32] = *b"peer-vault-test-master-key-32b!!";
const TENANT: &str = "vaulttenant";

fn peer_id(nibble: u8) -> Result<PeerId, Box<dyn std::error::Error + Send + Sync>> {
    Ok(PeerId::parse(format!("{nibble:064x}"))?)
}

fn scope(tenant: &str) -> Result<PeerAccess, Box<dyn std::error::Error + Send + Sync>> {
    scope_peer(tenant, 1)
}

fn scope_peer(tenant: &str, nibble: u8) -> Result<PeerAccess, Box<dyn std::error::Error + Send + Sync>> {
    let owner = TrustedPeerOwner::new(TenantId::new(tenant)?, CallerId::new("alice")?);
    Ok(PeerAccess::new(owner, peer_id(nibble)?, PeerOperation::Send))
}

fn presentation_record(batch_id: &str, text: &str) -> PreparedPresentation {
    PreparedPresentation::from_port(
        proto::PeerBatch {
            batch_id: Some(batch_id.to_owned()),
            ..Default::default()
        },
        vec![proto::PreparedMessage {
            text: Some(text.to_owned()),
            ..Default::default()
        }],
        format!("frame:{text}"),
    )
}

async fn open_vault(js: async_nats::jetstream::Context) -> Result<PeerVault, PeerVaultError> {
    open_tenant_vault(js, TENANT).await
}

async fn open_tenant_vault(js: async_nats::jetstream::Context, tenant: &str) -> Result<PeerVault, PeerVaultError> {
    let max_bytes = NonZeroU32::new(1_048_576).ok_or(PeerVaultError::Crypto)?;
    PeerVault::open(js, tenant, MASTER, max_bytes).await
}

async fn vault_last_sequence(
    js: &async_nats::jetstream::Context,
    tenant: &str,
) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let bucket = js.get_key_value(&format!("PEER_VAULT_{tenant}")).await?;
    Ok(bucket.stream.get_info().await?.state.last_sequence)
}

#[tokio::test]
async fn sealed_content_survives_restart_without_storing_plaintext() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let access = scope(TENANT)?;
    let text = MessageText::new("encrypted peer message with é".into())?;
    let binding = vault.seal(&access, &text).await?;

    let stored = broker
        .jetstream()
        .await
        .get_key_value(&format!("PEER_VAULT_{TENANT}"))
        .await?
        .entry(format!("content.{}", binding.content().reference().as_str()))
        .await?
        .ok_or("missing sealed content entry")?;
    let raw = stored.value;
    assert!(
        !raw.windows(text.as_str().len())
            .any(|window| window == text.as_str().as_bytes()),
        "plaintext must not appear in durable storage"
    );

    let reopened = open_vault(broker.jetstream().await).await?;
    let opened = reopened
        .open(&access, &binding)
        .await?
        .ok_or("content missing after reopen")?;
    assert_eq!(opened.as_str(), text.as_str());

    let again = reopened.seal(&access, &text).await?;
    assert_ne!(
        binding.content().reference().as_str(),
        again.content().reference().as_str()
    );
    assert_eq!(
        binding.content().semantic_fingerprint(),
        again.content().semantic_fingerprint()
    );
    assert_ne!(
        binding.content().semantic_fingerprint(),
        binding.content().reference().integrity_digest()
    );
    Ok(())
}

#[tokio::test]
async fn open_rejects_tampered_integrity_fingerprint_size_and_foreign_tenant() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let access = scope(TENANT)?;
    let text = MessageText::new("integrity checks".into())?;
    let binding = vault.seal(&access, &text).await?;

    let mut corrupted = binding.content().reference().to_claim_check();
    corrupted
        .digest
        .as_option_mut()
        .ok_or(PeerPortError::Integrity)?
        .value
        .as_mut()
        .ok_or(PeerPortError::Integrity)?[0] ^= 1;
    let bad_integrity = ContentBinding::from_port(
        TenantId::new(TENANT)?,
        SealedContentRef::new(corrupted)?,
        binding.content().size(),
        binding.content().semantic_fingerprint().to_vec(),
    )?;
    assert!(matches!(
        vault.open(&access, &bad_integrity).await,
        Err(PeerPortError::Integrity)
    ));

    let bad_size = ContentBinding::from_port(
        TenantId::new(TENANT)?,
        binding.content().reference().clone(),
        binding
            .content()
            .size()
            .checked_add(1)
            .ok_or(PeerPortError::Integrity)?,
        binding.content().semantic_fingerprint().to_vec(),
    )?;
    assert!(matches!(
        vault.open(&access, &bad_size).await,
        Err(PeerPortError::Integrity)
    ));

    let mut fingerprint = binding.content().semantic_fingerprint().to_vec();
    fingerprint[0] ^= 1;
    let bad_semantics = ContentBinding::from_port(
        TenantId::new(TENANT)?,
        binding.content().reference().clone(),
        binding.content().size(),
        fingerprint,
    )?;
    assert!(matches!(
        vault.open(&access, &bad_semantics).await,
        Err(PeerPortError::Integrity)
    ));

    let foreign = ContentBinding::from_port(
        TenantId::new("foreign")?,
        binding.content().reference().clone(),
        binding.content().size(),
        binding.content().semantic_fingerprint().to_vec(),
    )?;
    assert!(matches!(
        vault.open(&access, &foreign).await,
        Err(PeerPortError::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn presentation_insert_is_immutable_and_orphan_marks_without_expiry() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let peer = peer_id(2)?;
    let batch = BatchId::new("batch-1")?;
    let key = PresentationKey::new(TenantId::new(TENANT)?, peer.clone(), batch.clone());
    let record = presentation_record(batch.as_str(), "prepared payload");

    vault.insert(&key, &record).await?;
    vault.insert(&key, &record).await?;
    let first = vault.read(&key).await?.ok_or("presentation missing")?;
    assert_eq!(first.frame(), record.frame());
    assert_eq!(first.batch().batch_id, record.batch().batch_id);

    let conflicting = presentation_record(batch.as_str(), "different payload");
    assert!(matches!(
        vault.insert(&key, &conflicting).await,
        Err(PeerPortError::Conflict)
    ));
    let still = vault.read(&key).await?.ok_or("presentation lost after conflict")?;
    assert_eq!(still.frame(), record.frame());

    vault.orphan(&key).await?;
    vault.orphan(&key).await?;
    let retained = vault.read(&key).await?.ok_or("orphaned presentation was deleted")?;
    assert_eq!(retained.frame(), "frame:prepared payload");

    let status = broker
        .jetstream()
        .await
        .get_key_value(&format!("PEER_VAULT_{TENANT}"))
        .await?
        .status()
        .await?;
    assert!(status.max_age().is_zero(), "uncertain candidates must not expire");
    Ok(())
}

#[tokio::test]
async fn presentation_survives_vault_reopen() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let peer = peer_id(3)?;
    let batch = BatchId::new("batch-retry")?;
    let key = PresentationKey::new(TenantId::new(TENANT)?, peer, batch.clone());
    let record = presentation_record(batch.as_str(), "retry retained");
    vault.insert(&key, &record).await?;

    let reopened = open_vault(broker.jetstream().await).await?;
    let restored = reopened.read(&key).await?.ok_or("presentation missing after reopen")?;
    assert_eq!(restored.frame(), record.frame());
    assert_eq!(restored.batch().batch_id, record.batch().batch_id);
    Ok(())
}

#[tokio::test]
async fn a_bucket_with_an_expiry_cannot_receive_claim_checks() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let vault = open_vault(js.clone()).await?;
    let bucket = js.get_key_value(format!("PEER_VAULT_{TENANT}")).await?;
    let mut config = bucket.stream.get_info().await?.config;
    config.max_age = std::time::Duration::from_secs(300);
    js.update_stream(config).await?;
    let access = scope(TENANT)?;
    let text = MessageText::new("delivery must survive".into())?;
    assert!(matches!(
        vault.seal(&access, &text).await,
        Err(PeerPortError::Integrity)
    ));
    assert!(open_vault(js).await.is_err());
    Ok(())
}

#[tokio::test]
async fn seal_for_send_reuses_one_keyed_candidate_under_concurrency() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let left = open_vault(js.clone()).await?;
    let right = open_vault(js.clone()).await?;
    let access = scope(TENANT)?;
    let key = IdempotencyKey::new("shared_send")?;
    let text = MessageText::new("concurrent keyed candidate with é".into())?;

    let (first, second) = tokio::join!(
        left.seal_for_send(&access, &key, &text),
        right.seal_for_send(&access, &key, &text),
    );
    let first = first?;
    let second = second?;
    assert!(first == second);
    assert_eq!(vault_last_sequence(&js, TENANT).await?, 1);

    let retry = left.seal_for_send(&access, &key, &text).await?;
    assert!(retry == first);
    assert_eq!(vault_last_sequence(&js, TENANT).await?, 1);

    let reopened = open_vault(js).await?;
    let opened = reopened
        .open(&access, &first)
        .await?
        .ok_or("keyed candidate missing after reopen")?;
    assert_eq!(opened.as_str(), text.as_str());
    Ok(())
}

#[tokio::test]
async fn seal_for_send_keys_peers_and_text_remain_distinct() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let vault = open_vault(js.clone()).await?;
    let alice = scope_peer(TENANT, 1)?;
    let bob = scope_peer(TENANT, 2)?;
    let key = IdempotencyKey::new("base_key")?;
    let other_key = IdempotencyKey::new("other_key")?;
    let text = MessageText::new("base text".into())?;
    let changed = MessageText::new("changed text".into())?;

    let base = vault.seal_for_send(&alice, &key, &text).await?;
    let by_key = vault.seal_for_send(&alice, &other_key, &text).await?;
    let by_peer = vault.seal_for_send(&bob, &key, &text).await?;
    let by_text = vault.seal_for_send(&alice, &key, &changed).await?;

    let locators = [&base, &by_key, &by_peer, &by_text].map(|binding| binding.content().reference().as_str());
    assert_eq!(std::collections::BTreeSet::from(locators).len(), 4);
    assert_eq!(vault_last_sequence(&js, TENANT).await?, 4);

    for (access, binding, expected) in [
        (&alice, &base, text.as_str()),
        (&alice, &by_key, text.as_str()),
        (&bob, &by_peer, text.as_str()),
        (&alice, &by_text, changed.as_str()),
    ] {
        let opened = vault
            .open(access, binding)
            .await?
            .ok_or("distinct keyed candidate missing")?;
        assert_eq!(opened.as_str(), expected);
    }
    Ok(())
}

#[tokio::test]
async fn seal_for_send_refuses_corrupt_existing_envelope() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let vault = open_vault(js.clone()).await?;
    let access = scope(TENANT)?;
    let key = IdempotencyKey::new("corrupt_key")?;
    let text = MessageText::new("protect this envelope".into())?;
    let binding = vault.seal_for_send(&access, &key, &text).await?;

    let bucket = js.get_key_value(&format!("PEER_VAULT_{TENANT}")).await?;
    let storage_key = format!("content.{}", binding.content().reference().as_str());
    let stored = bucket
        .entry(storage_key.clone())
        .await?
        .ok_or("missing sealed content entry")?;
    let mut corrupted = stored.value.to_vec();
    corrupted[0] ^= 0xff;
    bucket.put(storage_key.clone(), corrupted.clone().into()).await?;
    let after_corrupt = vault_last_sequence(&js, TENANT).await?;

    assert!(matches!(
        vault.seal_for_send(&access, &key, &text).await,
        Err(PeerPortError::Integrity)
    ));
    let retained = bucket.entry(storage_key).await?.ok_or("corrupt envelope was removed")?;
    assert_eq!(retained.value, corrupted);
    assert_eq!(vault_last_sequence(&js, TENANT).await?, after_corrupt);
    Ok(())
}

fn sender_policy(f: &Fixture) -> Result<ManagedPeerPolicy, Box<dyn std::error::Error + Send + Sync>> {
    let alice = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let bob = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    Ok(ManagedPeerPolicy::new(
        EnrollmentIdentity::new(
            f.alice.clone(),
            InstallationId::new("install")?,
            NativeSessionId::new("alice")?,
        ),
        CollaborationRef::new("shared")?,
        vec![alice, bob],
    )?)
}

#[tokio::test]
async fn interrupted_sends_recover_candidates_before_acceptance() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let f = Fixture::new().await?;
    let tenant = f.alice.tenant().as_str();
    let alice = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let bob = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let policy = sender_policy(&f)?;
    let application = |vault| {
        PeerApplication::new(
            f.store.clone(),
            policy.clone(),
            f.clock.clone(),
            vault,
            f.cache.clone(),
            f.ids.clone(),
            f.catalog.clone(),
        )
    };
    let direct = f.send("direct", "review this");
    let role = proto::SendRequest {
        recipient_peer_id: None,
        private_role: proto::PrivateRoleTarget {
            role_id: Some("reviewer".into()),
            budget: Some(1),
            required_capabilities: vec![],
        }
        .into(),
        ..f.send("role", "review this")
    };
    // Lose both candidates before either an outbox or a pending queue append.
    {
        let vault = open_tenant_vault(js.clone(), tenant).await?;
        vault
            .seal_for_send(
                &PeerAccess::new(f.alice.clone(), alice.clone(), PeerOperation::Send),
                &IdempotencyKey::new("direct")?,
                &MessageText::new("review this".into())?,
            )
            .await?;
        application(vault).seal_pending_role(&f.alice, &role).await?;
    }
    assert_eq!(vault_last_sequence(&js, tenant).await?, 2);
    assert!(f.history(&alice).await?.outbox.is_empty());
    let replacement = application(open_tenant_vault(js.clone(), tenant).await?);
    replacement.send(&f.alice, direct).await?;
    assert_eq!(vault_last_sequence(&js, tenant).await?, 2);
    replacement.seal_pending_role(&f.alice, &role).await?;
    replacement.send_to_role(&f.alice, role, bob).await?;
    assert_eq!(vault_last_sequence(&js, tenant).await?, 2);
    assert_eq!(f.history(&alice).await?.outbox.len(), 2);
    Ok(())
}

#[tokio::test]
async fn accepted_send_retries_preserve_vault_across_reopen() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let f = Fixture::new().await?;
    let tenant = f.alice.tenant().as_str();
    let policy = sender_policy(&f)?;
    let application = |vault| {
        PeerApplication::new(
            f.store.clone(),
            policy.clone(),
            f.clock.clone(),
            vault,
            f.cache.clone(),
            f.ids.clone(),
            f.catalog.clone(),
        )
    };
    let app = application(open_tenant_vault(js.clone(), tenant).await?);
    let request = f.send("retry_key", "original text");
    let accepted = app.send(&f.alice, request.clone()).await?;
    drop(app);
    let after_accept = vault_last_sequence(&js, tenant).await?;
    assert_eq!(after_accept, 1);

    let reopened = application(open_tenant_vault(js.clone(), tenant).await?);
    assert_eq!(reopened.send(&f.alice, request.clone()).await?, accepted);
    for text in ["modified text", "short"] {
        assert!(matches!(
            reopened.send(&f.alice, f.send("retry_key", text)).await,
            Err(PeerApplicationError::Message(CommandError::Decide(
                MessageError::Conflict
            )))
        ));
    }
    assert_eq!(vault_last_sequence(&js, tenant).await?, after_accept);

    for i in 1..10 {
        reopened
            .send(&f.alice, f.send(&format!("fresh-{i}"), "new text"))
            .await?;
    }
    assert_eq!(vault_last_sequence(&js, tenant).await?, 10);
    assert!(matches!(
        reopened.send(&f.alice, f.send("over-limit", "extra text")).await,
        Err(PeerApplicationError::Message(CommandError::Decide(
            MessageError::RateLimited
        )))
    ));
    assert_eq!(reopened.send(&f.alice, request).await?, accepted);
    assert_eq!(vault_last_sequence(&js, tenant).await?, 10);
    Ok(())
}
