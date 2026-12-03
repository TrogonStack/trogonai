use anyhow::{Result, anyhow};
use async_nats::jetstream::{self, kv};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::watcher::Owner;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_decider_nats::ensure_bucket;

pub const MAX_TTL_SECONDS: u32 = 3600;
pub const PREFIX: &str = "brdh_";

pub fn now() -> Result<u64, std::time::SystemTimeError> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[derive(Clone)]
pub struct Handles(kv::Store);

#[derive(Serialize, Deserialize)]
struct Handle {
    board: String,
    owner: Owner,
}

impl Handles {
    pub(crate) async fn open(js: &jetstream::Context) -> Result<Self> {
        Ok(Self(
            ensure_bucket(
                js,
                kv::Config {
                    bucket: "board-handles".into(),
                    max_age: Duration::from_secs(MAX_TTL_SECONDS.into()),
                    history: 1,
                    ..Default::default()
                },
            )
            .await?,
        ))
    }

    pub async fn issue(&self, board: &str, owner: Owner) -> Result<String> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| anyhow!("credential entropy unavailable"))?;
        let token = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(random));
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()));
        self.0
            .create(
                key,
                serde_json::to_vec(&Handle {
                    board: board.into(),
                    owner,
                })?
                .into(),
            )
            .await?;
        Ok(token)
    }

    pub async fn resolve(&self, token: &str, board: &str) -> Result<Option<Owner>> {
        if token.len() != PREFIX.len() + 43 || !token.starts_with(PREFIX) {
            return Ok(None);
        }
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()));
        let Some(bytes) = self.0.get(key).await? else {
            return Ok(None);
        };
        let h: Handle = serde_json::from_slice(&bytes)?;
        let now = now()?;
        Ok((h.board == board
            && h.owner.delegated_cap.is_some()
            && h.owner.delegated_until.is_some_and(|expiry| expiry > now))
        .then_some(h.owner))
    }
}
