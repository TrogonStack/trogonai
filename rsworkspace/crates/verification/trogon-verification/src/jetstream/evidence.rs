use super::constants::{BUCKET, MAX_EVIDENCE};
use std::time::Duration;

use anyhow::{Result, ensure};
use async_nats::jetstream::{
    self,
    object_store::ObjectStore,
    stream::{Config, DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use super::JetStreamJournal;
use crate::valid_token;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub generation: String,
    pub digest: String,
    pub length: u64,
}

pub(super) async fn open(js: &jetstream::Context, replicas: usize, provision: bool) -> Result<ObjectStore> {
    let name = format!("OBJ_{BUCKET}");
    let subjects = [format!("$O.{BUCKET}.C.>"), format!("$O.{BUCKET}.M.>")];
    if provision {
        // async-nats create_object_store enables direct metadata reads from replicas.
        js.create_stream(Config {
            name: name.clone(),
            subjects: subjects.to_vec(),
            storage: StorageType::File,
            max_bytes: 512 << 20,
            num_replicas: replicas,
            discard: DiscardPolicy::New,
            allow_rollup: true,
            allow_direct: false,
            mirror_direct: false,
            ..Config::default()
        })
        .await?;
    }
    let bucket = js.get_object_store(BUCKET).await?;
    let stream = js.get_stream(name).await?;
    let cfg = &stream.cached_info().config;
    super::require_leader_reads(cfg)?;
    ensure!(
        cfg.subjects.len() == subjects.len()
            && subjects.iter().all(|s| cfg.subjects.contains(s))
            && cfg.storage == StorageType::File
            && cfg.num_replicas == replicas
            && cfg.persist_mode != Some(PersistenceMode::Async)
            && !cfg.no_ack
            && cfg.retention == RetentionPolicy::Limits
            && cfg.discard == DiscardPolicy::New
            && cfg.max_age.is_zero()
            && !cfg.allow_message_ttl
            && cfg.max_messages_per_subject <= 0
            && cfg.subject_transform.is_none()
            && cfg.sources.is_none()
            && cfg.mirror.is_none()
            && cfg.republish.is_none(),
        "unsafe verification evidence bucket"
    );
    Ok(bucket)
}

impl JetStreamJournal {
    pub async fn stage(&self, project: &str, mut data: &[u8]) -> Result<Evidence> {
        ensure!(valid_token(project), "invalid verification project");
        let length = data.len() as u64;
        ensure!((1..=MAX_EVIDENCE).contains(&length), "invalid evidence size");
        let reference = Evidence {
            generation: Uuid::new_v4().simple().to_string(),
            digest: hex::encode(Sha256::digest(data)),
            length,
        };
        let name = format!("{project}.{}", reference.generation);
        self.bucket.put(name.as_str(), &mut data).await?;
        self.retrieve(project, &reference).await?;
        Ok(reference)
    }

    pub async fn retrieve(&self, project: &str, reference: &Evidence) -> Result<Vec<u8>> {
        ensure!(
            valid_token(project)
                && valid_token(&reference.generation)
                && reference.generation.len() == 32
                && (1..=MAX_EVIDENCE).contains(&reference.length),
            "invalid verification evidence reference"
        );
        let name = format!("{project}.{}", reference.generation);
        let info = self.bucket.info(&name).await?;
        ensure!(
            info.name == name
                && info.bucket == BUCKET
                && !info.deleted
                && info.options.as_ref().is_none_or(|o| o.link.is_none())
                && info.size as u64 == reference.length,
            "wrong verification evidence identity or length"
        );
        let object = self.bucket.get(&name).await?;
        ensure!(object.info() == &info, "evidence generation changed during read");
        let mut data = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(30),
            object.take(reference.length + 1).read_to_end(&mut data),
        )
        .await??;
        ensure!(
            data.len() as u64 == reference.length && hex::encode(Sha256::digest(&data)) == reference.digest,
            "verification evidence readback failed"
        );
        Ok(data)
    }
}
