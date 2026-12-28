#![allow(clippy::unwrap_used)]

use std::num::NonZeroU32;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{ChannelPrincipal, ChannelScope, ChannelStreamId, MessageId};
use trogon_team_nats::{ChannelVault, ChannelVaultError};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const MASTER: [u8; 32] = [42; 32];
const TENANT: &str = "vaulttenant";

fn stream(tenant: &str) -> ChannelStreamId {
    ChannelStreamId::try_from(ChannelScope::new(tenant, "shop", "checkout", "reviews").unwrap()).unwrap()
}

fn sender(name: &str) -> ChannelPrincipal {
    ChannelPrincipal::new(name).unwrap()
}

fn message_id(value: &str) -> MessageId {
    MessageId::new(value).unwrap()
}

async fn open_vault(js: async_nats::jetstream::Context) -> Result<ChannelVault, ChannelVaultError> {
    let capacity = NonZeroU32::new(1_048_576).ok_or(ChannelVaultError::Crypto)?;
    ChannelVault::open(js, TENANT, MASTER, capacity).await
}

#[tokio::test]
async fn sealed_payload_survives_restart_without_storing_plaintext() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let channel = stream(TENANT);
    let principal = sender("ada");
    let id = message_id("msg-restart");
    let text = "encrypted channel message with é";

    let sealed = vault.seal(&channel, &principal, &id, text).await?;

    let stored = broker
        .jetstream()
        .await
        .get_key_value(&format!("CHANNEL_VAULT_{TENANT}"))
        .await?
        .entry(format!("payload.{}", sealed.locator()))
        .await?
        .ok_or("missing sealed payload entry")?;
    assert!(
        !stored.value.windows(text.len()).any(|window| window == text.as_bytes()),
        "plaintext must not appear in durable storage"
    );

    let reopened = open_vault(broker.jetstream().await).await?;
    let opened = reopened.read(&channel, &principal, &id, &sealed).await?;
    assert_eq!(opened, text);

    assert!(reopened.read(&channel, &sender("sol"), &id, &sealed).await.is_err());
    assert!(
        reopened
            .read(&channel, &principal, &message_id("other"), &sealed)
            .await
            .is_err()
    );
    let other = ChannelStreamId::try_from(ChannelScope::new(TENANT, "shop", "checkout", "billing")?)?;
    assert!(reopened.read(&other, &principal, &id, &sealed).await.is_err());
    let changed = trogon_team::SealedPayloadRef::new(sealed.locator(), [0; 32])?;
    assert!(reopened.read(&channel, &principal, &id, &changed).await.is_err());
    let again = reopened.seal(&channel, &principal, &id, text).await?;
    assert_eq!(again, sealed);
    Ok(())
}

#[tokio::test]
async fn identical_retry_keeps_ref_and_conflicting_content_fails() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let channel = stream(TENANT);
    let principal = sender("sol");
    let id = message_id("msg-conflict");

    let first = vault.seal(&channel, &principal, &id, "first body").await?;
    let retry = vault.seal(&channel, &principal, &id, "first body").await?;
    assert_eq!(retry, first);

    assert!(matches!(
        vault.seal(&channel, &principal, &id, "different body").await,
        Err(ChannelVaultError::Conflict)
    ));
    assert_eq!(vault.read(&channel, &principal, &id, &first).await?, "first body");
    Ok(())
}

#[tokio::test]
async fn seal_and_read_deny_foreign_tenant_scope() -> TestResult {
    let broker = JetStreamTestServer::start().await;
    let vault = open_vault(broker.jetstream().await).await?;
    let foreign = stream("foreign");
    let principal = sender("ada");
    let id = message_id("msg-denied");

    assert!(matches!(
        vault.seal(&foreign, &principal, &id, "out of scope").await,
        Err(ChannelVaultError::Denied)
    ));

    let local = stream(TENANT);
    let sealed = vault.seal(&local, &principal, &id, "in scope").await?;
    assert!(matches!(
        vault.read(&foreign, &principal, &id, &sealed).await,
        Err(ChannelVaultError::Denied)
    ));
    Ok(())
}
