use chrono::{DateTime, Utc};
use trogon_peer::{BatchId, MessageId};
use trogon_peer_service::{BatchIdGenerator, MessageIdGenerator, PeerClock, PeerPortError};
use trogon_std::env::ReadEnv;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub(super) struct Runtime;

impl PeerClock for Runtime {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

impl MessageIdGenerator for Runtime {
    fn message_id(&self) -> Result<MessageId, PeerPortError> {
        MessageId::new(Uuid::new_v4().simple().to_string()).map_err(|_| PeerPortError::Unavailable)
    }
}

impl BatchIdGenerator for Runtime {
    fn batch_id(&self) -> Result<BatchId, PeerPortError> {
        BatchId::new(Uuid::new_v4().simple().to_string()).map_err(|_| PeerPortError::Unavailable)
    }
}

pub(crate) fn vault_key(env: &impl ReadEnv) -> anyhow::Result<[u8; 32]> {
    let invalid = || anyhow::anyhow!("managed peers require a 32-byte TROGONAI_PEER_VAULT_KEY_HEX");
    let raw = Zeroizing::new(env.var("TROGONAI_PEER_VAULT_KEY_HEX").map_err(|_| invalid())?);
    let mut key = Zeroizing::new([0; 32]);
    hex::decode_to_slice(raw.as_bytes(), &mut *key).map_err(|_| invalid())?;
    anyhow::ensure!(*key != [0; 32], "invalid managed peer vault key");
    Ok(*key)
}
