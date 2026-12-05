use std::time::{SystemTime, UNIX_EPOCH};

use zeroize::Zeroizing;

const MAGIC: &[u8; 8] = b"TGCAP001";
const MAX_FIELD_LEN: usize = 4096;

/// The plaintext a capsule stores, before custody seals it.
///
/// The verifier is the only secret. The rest is the exact binding consume
/// checks, so a capsule cannot be replayed under another tenant, project,
/// attempt, or capsule reference.
pub(crate) struct CapsuleRecord {
    pub(crate) capsule_ref: String,
    pub(crate) tenant: String,
    pub(crate) project: String,
    pub(crate) attempt: String,
    pub(crate) expires_at: SystemTime,
    pub(crate) verifier: Zeroizing<String>,
}

impl CapsuleRecord {
    /// Encodes into a zeroizing buffer. The caller seals it immediately and
    /// never writes it anywhere else.
    pub(crate) fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(256));
        out.extend_from_slice(MAGIC);
        put(&mut out, self.capsule_ref.as_bytes());
        put(&mut out, self.tenant.as_bytes());
        put(&mut out, self.project.as_bytes());
        put(&mut out, self.attempt.as_bytes());
        let (seconds, nanos) = parts(self.expires_at);
        out.extend_from_slice(&seconds.to_be_bytes());
        out.extend_from_slice(&nanos.to_be_bytes());
        put(&mut out, self.verifier.as_bytes());
        out
    }

    pub(crate) fn decode(mut input: &[u8]) -> Result<Self, CapsuleRecordError> {
        let magic = take(&mut input, MAGIC.len())?;
        if magic != MAGIC {
            return Err(CapsuleRecordError::Malformed);
        }
        let capsule_ref = text(take_field(&mut input)?)?;
        let tenant = text(take_field(&mut input)?)?;
        let project = text(take_field(&mut input)?)?;
        let attempt = text(take_field(&mut input)?)?;
        let seconds = take(&mut input, 8)?;
        let nanos = take(&mut input, 4)?;
        let mut seconds_bytes = [0u8; 8];
        seconds_bytes.copy_from_slice(seconds);
        let mut nanos_bytes = [0u8; 4];
        nanos_bytes.copy_from_slice(nanos);
        let expires_at = system_time(i64::from_be_bytes(seconds_bytes), u32::from_be_bytes(nanos_bytes))?;
        let verifier = Zeroizing::new(text(take_field(&mut input)?)?);
        if !input.is_empty() {
            return Err(CapsuleRecordError::Malformed);
        }
        Ok(Self {
            capsule_ref,
            tenant,
            project,
            attempt,
            expires_at,
            verifier,
        })
    }
}

impl std::fmt::Debug for CapsuleRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapsuleRecord")
            .field("capsule_ref", &self.capsule_ref)
            .field("tenant", &self.tenant)
            .field("project", &self.project)
            .field("attempt", &self.attempt)
            .field("expires_at", &self.expires_at)
            .field("verifier", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum CapsuleRecordError {
    #[error("capsule record is malformed")]
    Malformed,
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8], CapsuleRecordError> {
    if input.len() < len {
        return Err(CapsuleRecordError::Malformed);
    }
    let (head, tail) = input.split_at(len);
    *input = tail;
    Ok(head)
}

fn take_field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], CapsuleRecordError> {
    let len = take(input, 4)?;
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(len);
    let len = u32::from_be_bytes(bytes) as usize;
    if len > MAX_FIELD_LEN {
        return Err(CapsuleRecordError::Malformed);
    }
    take(input, len)
}

fn text(bytes: &[u8]) -> Result<String, CapsuleRecordError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| CapsuleRecordError::Malformed)
}

fn parts(time: SystemTime) -> (i64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => (
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
            duration.subsec_nanos(),
        ),
        Err(_) => (0, 0),
    }
}

fn system_time(seconds: i64, nanos: u32) -> Result<SystemTime, CapsuleRecordError> {
    if seconds < 0 || nanos >= 1_000_000_000 {
        return Err(CapsuleRecordError::Malformed);
    }
    UNIX_EPOCH
        .checked_add(std::time::Duration::new(seconds as u64, nanos))
        .ok_or(CapsuleRecordError::Malformed)
}
