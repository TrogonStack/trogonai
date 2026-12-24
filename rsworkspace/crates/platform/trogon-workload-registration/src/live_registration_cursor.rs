use std::time::SystemTime;

use async_nats::HeaderMap;
use async_nats::datetime::DateTime;
use async_nats::jetstream::kv::Operation;
use async_nats::jetstream::stream::Config;
use trogon_nats::jetstream::strict_kv::strict_native_kv_operation;
use trogon_workload_identity::RegistrationSet;

use crate::{LiveReadError, LiveRegistration, MAX_SNAPSHOT_BYTES, Sha256Digest};

/// What a live registration reader has accepted so far: the stream incarnation it first trusted, the last entry it
/// read, and the newest set it handed out. It does no I/O, so every check is testable without a server.
#[derive(Debug)]
pub(crate) struct LiveRegistrationCursor {
    live: LiveRegistration,
    created: Option<DateTime>,
    sequence: u64,
    digest: Option<Sha256Digest>,
    accepted: Option<RegistrationSet>,
    current: bool,
}

impl LiveRegistrationCursor {
    pub(crate) fn new(live: LiveRegistration) -> Self {
        Self {
            live,
            created: None,
            sequence: 0,
            digest: None,
            accepted: None,
            current: false,
        }
    }

    pub(crate) fn live(&self) -> &LiveRegistration {
        &self.live
    }

    /// Whether `sequence` is an entry this cursor has not read yet, so the stream must be re-checked before it is
    /// trusted.
    pub(crate) fn is_new(&self, sequence: u64) -> bool {
        sequence != self.sequence
    }

    /// Forgets that the last set handed out is current, so the next accepted read hands it out again.
    pub(crate) fn invalidate(&mut self) {
        self.current = false;
    }

    /// Refuses a stream that is not the protected profile, or not the incarnation first trusted.
    pub(crate) fn check_stream(&mut self, config: &Config, created: DateTime) -> Result<(), LiveReadError> {
        self.live.check_stream(config).map_err(LiveReadError::Stream)?;
        if *self.created.get_or_insert(created) != created {
            return Err(LiveReadError::Incarnation);
        }
        Ok(())
    }

    /// Accepts the scope's last entry. Returns the set to apply, or `None` when it is the entry already handed out and
    /// nothing failed since.
    pub(crate) fn entry(
        &mut self,
        sequence: u64,
        subject: &str,
        headers: &HeaderMap,
        payload: &[u8],
        now: SystemTime,
    ) -> Result<Option<RegistrationSet>, LiveReadError> {
        let digest = (payload.len() <= MAX_SNAPSHOT_BYTES).then(|| Sha256Digest::hash(payload));
        if sequence < self.sequence || (sequence == self.sequence && (digest.is_none() || digest != self.digest)) {
            return Err(LiveReadError::Revision);
        }
        if sequence != self.sequence {
            self.current = false;
        }
        self.sequence = sequence;
        self.digest = digest;
        let operation = strict_native_kv_operation(Some(headers)).map_err(|_| LiveReadError::Removed)?;
        if subject != self.live.subject() || operation != Operation::Put {
            return Err(LiveReadError::Removed);
        }
        if self.current {
            return Ok(None);
        }
        let set = self.live.decode(payload, now).map_err(LiveReadError::Projection)?;
        if self
            .accepted
            .as_ref()
            .is_some_and(|accepted| rolls_back(&set, accepted))
        {
            return Err(LiveReadError::Rollback);
        }
        self.accepted = Some(set.clone());
        self.current = true;
        Ok(Some(set))
    }
}

/// Whether `set` is older than `accepted`, or claims a revision already accepted with different content.
fn rolls_back(set: &RegistrationSet, accepted: &RegistrationSet) -> bool {
    set.registration_revision() < accepted.registration_revision()
        || set.trust_revision() < accepted.trust_revision()
        || (set.registration_revision() == accepted.registration_revision() && set != accepted)
        || (set.approved_roots() != accepted.approved_roots() && set.trust_revision() <= accepted.trust_revision())
}

#[cfg(test)]
mod tests;
