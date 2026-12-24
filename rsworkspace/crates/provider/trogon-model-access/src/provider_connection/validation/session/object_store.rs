//! Read non-secret Ready attestations from one deployment-owned Object Store.
//! The ordinary ObjectStore::get re-fetches metadata and follows links, even
//! across buckets. Pin one metadata version and read its concrete chunk subject
//! through the stream leader instead.

use std::io::{self, Cursor, ErrorKind};

use async_nats::jetstream::{
    Context,
    message::StreamMessage,
    object_store::ObjectInfo,
    stream::{Config, DiscardPolicy, PersistenceMode, RawMessageErrorKind, RetentionPolicy, StorageType, Stream},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use sha2::{Digest as _, Sha256};
use trogon_nats::jetstream::{ClaimBucket, NatsObjectStore, ObjectStorePut};

use super::constants::{EVIDENCE_DOMAIN, MAX_EVIDENCE_CHUNKS, MAX_METADATA_BYTES, OBJECT_NUID_LENGTH};
use super::{
    ATTESTATION_TIMEOUT, MAX_ATTESTATION_BYTES, NatsToken, ReadyEvidenceReader, SessionKey, TenantAccount, wire,
};

/// Shared by the attestation publisher and reader. Hash the exact opaque
/// locator, including any separators, with the full length-delimited scope.
pub fn ready_evidence_object_name(
    bucket: &ClaimBucket,
    tenant: &TenantAccount,
    key: &SessionKey,
    attempt: &str,
    locator: &wire::StorageLocator,
) -> io::Result<String> {
    if !(1..=128).contains(&attempt.len())
        || !attempt
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || !(1..=4096).contains(&locator.value.len())
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut hash = Sha256::new();
    hash.update(EVIDENCE_DOMAIN);
    for field in [
        bucket.as_str(),
        tenant.as_str(),
        key.namespace().as_str(),
        key.session_id(),
        attempt,
        locator.value.as_str(),
    ] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    Ok(format!("ready-v1-{}", hex::encode(hash.finalize())))
}

/// A supervisor-side writer for original, non-secret attestation bytes.
/// Only the trusted producer receives write access to the evidence bucket.
/// Publishing a claim neither signs the evidence nor marks the Session Ready.
pub struct JetStreamReadyEvidencePublisher {
    store: NatsObjectStore,
    reader: JetStreamReadyEvidenceReader,
}

impl JetStreamReadyEvidencePublisher {
    /// Bind a pre-provisioned bucket and pin its identity for this writer's lifetime.
    pub async fn bind(
        context: &Context,
        bucket: ClaimBucket,
        tenant: TenantAccount,
        namespace: NatsToken,
    ) -> io::Result<Self> {
        let reader = JetStreamReadyEvidenceReader::bind(context, bucket, tenant, namespace).await?;
        let store = NatsObjectStore::open(context, reader.bucket.as_str())
            .await
            .map_err(unavailable)?;
        reader.check_store().await?;
        Ok(Self { store, reader })
    }

    pub(super) async fn confirm(
        &self,
        launch: &super::ReadyLaunch,
        claim: &wire::ClaimCheck,
    ) -> Result<(), super::SessionRouteError> {
        super::read_attestation(
            &self.reader,
            &launch.tenant,
            &launch.key,
            &launch.attempt,
            &claim.storage_ref,
            ATTESTATION_TIMEOUT,
            |stored| claim.digest.algorithm == "sha256" && claim.digest.value == Sha256::digest(stored).as_slice(),
        )
        .await
        .map(|_| ())
    }

    /// Use the returned claim as ready_attestation_ref. Retain that exact
    /// claim across retries of the Ready transition.
    pub async fn publish(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
        original: &[u8],
    ) -> io::Result<wire::ClaimCheck> {
        if tenant != &self.reader.tenant
            || key.namespace() != &self.reader.namespace
            || !(1..=MAX_ATTESTATION_BYTES).contains(&original.len())
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        // An Object Store put can replace an existing object. Never let a caller
        // supply a destination or reuse a previous attempt's locator.
        let locator = wire::StorageLocator {
            value: uuid::Uuid::new_v4().simple().to_string(),
        };
        let name = ready_evidence_object_name(&self.reader.bucket, tenant, key, attempt, &locator)?;
        tokio::time::timeout(ATTESTATION_TIMEOUT, async {
            self.reader.check_store().await?;
            let mut bytes = original;
            self.store.put(&name, &mut bytes).await.map_err(unavailable)?;
            let stored = self
                .reader
                .open(tenant, key, attempt, &locator)
                .await?
                .ok_or(ErrorKind::NotFound)?;
            if stored.get_ref().as_slice() != original {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(wire::ClaimCheck {
                storage_ref: locator.into(),
                digest: wire::Digest {
                    algorithm: "sha256".into(),
                    value: Sha256::digest(original).to_vec(),
                }
                .into(),
            })
        })
        .await
        .map_err(|_| io::Error::from(ErrorKind::TimedOut))?
    }
}

/// The workload requires stream INFO and MSG.GET access for the entire
/// selected bucket. Bind a dedicated bucket that contains only evidence.
pub struct JetStreamReadyEvidenceReader {
    stream: Stream,
    bucket: ClaimBucket,
    tenant: TenantAccount,
    namespace: NatsToken,
}

impl JetStreamReadyEvidenceReader {
    /// Open an existing Object Store without provisioning it or a consumer.
    pub async fn bind(
        context: &Context,
        bucket: ClaimBucket,
        tenant: TenantAccount,
        namespace: NatsToken,
    ) -> io::Result<Self> {
        let stream = context.get_stream(format!("OBJ_{bucket}")).await.map_err(unavailable)?;
        check_config(&stream.cached_info().config, &bucket)?;
        Ok(Self {
            stream,
            bucket,
            tenant,
            namespace,
        })
    }

    async fn check_store(&self) -> io::Result<()> {
        let current = self.stream.get_info().await.map_err(unavailable)?;
        if current.created != self.stream.cached_info().created {
            return Err(ErrorKind::InvalidData.into());
        }
        check_config(&current.config, &self.bucket)
    }

    async fn read_pinned(&self, name: &str, metadata: StreamMessage) -> io::Result<Option<Cursor<Vec<u8>>>> {
        if metadata.subject.as_str() != metadata_subject(&self.bucket, name)
            || metadata.payload.len() > MAX_METADATA_BYTES
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let info: ObjectInfo = serde_json::from_slice(&metadata.payload).map_err(|_| ErrorKind::InvalidData)?;
        if info.name != name
            || info.bucket != self.bucket.as_str()
            || info.options.as_ref().is_some_and(|options| options.link.is_some())
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if info.deleted {
            return Ok(None);
        }
        if info.nuid.len() != OBJECT_NUID_LENGTH
            || !info.nuid.bytes().all(|c| c.is_ascii_alphanumeric())
            || !(1..=MAX_ATTESTATION_BYTES).contains(&info.size)
            || !(1..=MAX_EVIDENCE_CHUNKS.min(info.size)).contains(&info.chunks)
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let body = self.chunks(&info, metadata.sequence).await?;
        let digest = format!("SHA-256={}", URL_SAFE.encode(Sha256::digest(&body)));
        if info.digest.as_deref() != Some(digest.as_str()) {
            return Err(ErrorKind::InvalidData.into());
        }
        self.check_store().await?;
        let latest = self
            .stream
            .get_last_raw_message_by_subject(metadata.subject.as_str())
            .await
            .map_err(unavailable)?;
        if latest.sequence != metadata.sequence
            || latest.subject != metadata.subject
            || latest.payload != metadata.payload
        {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(Some(Cursor::new(body)))
    }

    async fn chunks(&self, info: &ObjectInfo, metadata_sequence: u64) -> io::Result<Vec<u8>> {
        let subject = format!("$O.{}.C.{}", self.bucket, info.nuid);
        let mut body = Vec::with_capacity(info.size);
        let mut next = 1;
        for _ in 0..info.chunks {
            let chunk = self
                .stream
                .get_first_raw_message_by_subject(&subject, next)
                .await
                .map_err(unavailable)?;
            if chunk.subject.as_str() != subject
                || chunk.sequence < next
                || chunk.sequence >= metadata_sequence
                || chunk.payload.is_empty()
                || chunk.payload.len() > info.size - body.len()
            {
                return Err(ErrorKind::InvalidData.into());
            }
            body.extend_from_slice(&chunk.payload);
            // Each chunk strictly precedes the metadata, so the increment fits.
            next = chunk.sequence + 1;
        }
        match self.stream.get_first_raw_message_by_subject(&subject, next).await {
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound && body.len() == info.size => Ok(body),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }
}

impl ReadyEvidenceReader for JetStreamReadyEvidenceReader {
    type Body = Cursor<Vec<u8>>;

    async fn open(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
        locator: &wire::StorageLocator,
    ) -> io::Result<Option<Self::Body>> {
        if tenant != &self.tenant || key.namespace() != &self.namespace {
            return Ok(None);
        }
        let name = ready_evidence_object_name(&self.bucket, tenant, key, attempt, locator)?;
        self.check_store().await?;
        let subject = metadata_subject(&self.bucket, &name);
        match self.stream.get_last_raw_message_by_subject(&subject).await {
            Ok(metadata) => self.read_pinned(&name, metadata).await,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
            Err(error) => Err(unavailable(error)),
        }
    }
}

fn metadata_subject(bucket: &ClaimBucket, name: &str) -> String {
    format!("$O.{bucket}.M.{}", URL_SAFE.encode(name))
}

fn check_config(config: &Config, bucket: &ClaimBucket) -> io::Result<()> {
    if config.name != format!("OBJ_{bucket}")
        || config.subjects.len() != 2
        || !config.subjects.contains(&format!("$O.{bucket}.C.>"))
        || !config.subjects.contains(&format!("$O.{bucket}.M.>"))
        || config.storage != StorageType::File
        || config.retention != RetentionPolicy::Limits
        || config.discard != DiscardPolicy::New
        || !config.allow_rollup
        || !config.max_age.is_zero()
        || config.allow_message_ttl
        || config.persist_mode == Some(PersistenceMode::Async)
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
        || config.subject_transform.is_some()
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

fn unavailable<T>(_: T) -> io::Error {
    io::Error::other("Ready evidence store unavailable")
}

#[cfg(test)]
mod tests;
