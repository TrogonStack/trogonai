use std::num::NonZeroU32;

use trogon_decider_runtime::CommandError;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_peer::{
    BatchId, CallerId, CollaborationRef, EnrollmentIdentity, InstallationId, MessageError, NativeSessionId, PeerId,
    SealedContentRef, TenantId, TrustedPeerOwner,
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
    let owner = TrustedPeerOwner::new(TenantId::new(tenant)?, CallerId::new("alice")?);
    Ok(PeerAccess::new(owner, peer_id(1)?, PeerOperation::Send))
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
async fn accepted_send_retries_preserve_vault_across_reopen() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let js = broker.jetstream().await;
    let f = Fixture::new().await?;
    let tenant = f.alice.tenant().as_str();
    let alice = PeerId::parse(f.a.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let bob = PeerId::parse(f.b.peer_id.clone().ok_or(PeerPortError::Integrity)?)?;
    let policy = ManagedPeerPolicy::new(
        EnrollmentIdentity::new(
            f.alice.clone(),
            InstallationId::new("install")?,
            NativeSessionId::new("alice")?,
        ),
        CollaborationRef::new("shared")?,
        vec![alice, bob],
    )?;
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
