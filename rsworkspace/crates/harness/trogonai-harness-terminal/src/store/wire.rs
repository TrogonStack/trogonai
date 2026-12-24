//! The shapes a store reads and writes for events and a close.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, OwnerCatalogPrincipal};
use crate::checkpoint::CheckpointChecksum;
use crate::cursor::RawCursor;
use crate::lifecycle::Lifecycle;
use crate::message::HostEvent;
use trogonai_harness_types::SessionId;

use super::{
    AUTHORITY_SCHEMA_VERSION, CLOSE_TRANSACTION_SCHEMA_VERSION, EVENT_SCHEMA_VERSION,
    OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION,
};

/// `HostEvent`'s own JSON encoding, matching [`HostEvent::label`].
///
/// `HostEvent` itself carries no `serde` derive, since its other use (the binary message
/// protocol in [`crate::message`]) has no JSON on that path; this impl is the store's own, for
/// the fields that do.
impl Serialize for HostEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.label())
    }
}

impl<'de> Deserialize<'de> for HostEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let label = String::deserialize(deserializer)?;
        match label.as_str() {
            "lifecycle" => Ok(Self::Lifecycle),
            "output" => Ok(Self::Output),
            "screen_recovery" => Ok(Self::ScreenRecovery),
            "authority_revoked" => Ok(Self::AuthorityRevoked),
            _ => Err(D::Error::unknown_variant(
                &label,
                &["lifecycle", "output", "screen_recovery", "authority_revoked"],
            )),
        }
    }
}

/// A [`DurableEvent`] that names nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a durable event needs a nonzero id")]
pub struct InvalidDurableEventError;

/// The name [`InvalidDurableEventError`] had before every error type ended in `Error`.
pub type InvalidDurableEvent = InvalidDurableEventError;

/// Something a host said, as a store writes it down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DurableEvent {
    /// This event's place in the session's own sequence. Never zero.
    pub id: u64,
    /// What kind of thing happened.
    pub kind: HostEvent,
    /// Where the session's life stood when it happened.
    pub lifecycle: Lifecycle,
    /// Where in the raw output it happened.
    pub cursor: RawCursor,
    /// When it happened.
    pub created_at_ms: i64,
}

impl DurableEvent {
    /// Whether this event names an id.
    ///
    /// # Errors
    ///
    /// [`InvalidDurableEventError`] when the id is zero.
    pub const fn validate(&self) -> Result<(), InvalidDurableEventError> {
        if self.id == 0 {
            return Err(InvalidDurableEventError);
        }
        Ok(())
    }
}

/// A [`JournalFile`] that names no file, or whose range does not add up to its
/// own declared length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a journal file needs a nonzero id and a range as long as its payload")]
pub struct InvalidJournalFileError;

/// The name [`InvalidJournalFileError`] had before every error type ended in `Error`.
pub type InvalidJournalFile = InvalidJournalFileError;

/// One segment of a session's raw output, as a store writes it down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JournalFile {
    /// This file's place in the session's own sequence. Never zero.
    pub file_id: u64,
    /// The stretch of raw output it holds.
    pub range: crate::cursor::RawRange,
    /// How many bytes it holds. Always the length of `range`.
    pub payload_bytes: u64,
    /// The fingerprint of what it holds.
    pub checksum: CheckpointChecksum,
}

impl JournalFile {
    /// Whether this file names an id and a payload length that matches its own
    /// range.
    ///
    /// # Errors
    ///
    /// [`InvalidJournalFileError`] when the id is zero or the range's length is not
    /// `payload_bytes`.
    pub const fn validate(&self) -> Result<(), InvalidJournalFileError> {
        if self.file_id == 0 {
            return Err(InvalidJournalFileError);
        }
        if self.range.end().offset() - self.range.start().offset() != self.payload_bytes {
            return Err(InvalidJournalFileError);
        }
        Ok(())
    }
}

const fn default_event_schema_version() -> u16 {
    EVENT_SCHEMA_VERSION
}

/// An event, as a store writes it down on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EventWire {
    /// The version this was written under.
    #[serde(default = "default_event_schema_version")]
    pub schema_version: u16,
    /// The event.
    pub event: DurableEvent,
}

const fn default_close_transaction_schema_version() -> u16 {
    CLOSE_TRANSACTION_SCHEMA_VERSION
}

/// A [`CloseTransaction`] whose schema, clock, authority event or lifecycle
/// event does not hang together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a close transaction's schema, clock, authority event and lifecycle event all have to agree")]
pub struct InvalidCloseTransactionError;

/// The name [`InvalidCloseTransactionError`] had before every error type ended in `Error`.
pub type InvalidCloseTransaction = InvalidCloseTransactionError;

/// A close on its way to becoming durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CloseTransaction {
    /// The version this was written under.
    #[serde(default = "default_close_transaction_schema_version")]
    pub schema_version: u16,
    /// When this transaction was last written.
    pub updated_at_ms: i64,
    /// What the caller that asked for the close believed the authority record
    /// looked like, if it said.
    pub initiator_verifier: Option<CheckpointChecksum>,
    /// The generation the close revokes authority under.
    pub authority_generation: AuthorityGeneration,
    /// The event that tells the session its authority was revoked.
    pub authority_event: DurableEvent,
    /// The event that tells the session it closed, once recovery reaches that
    /// far.
    #[serde(default)]
    pub lifecycle_event: Option<DurableEvent>,
}

impl CloseTransaction {
    /// Whether this transaction's schema, clock, authority event and lifecycle
    /// event all hang together.
    ///
    /// # Errors
    ///
    /// [`InvalidCloseTransactionError`] when the schema version is not the current
    /// one, the clock is negative, the authority event is not an
    /// [`HostEvent::AuthorityRevoked`] event, or the lifecycle event, when
    /// there is one, is not a [`HostEvent::Lifecycle`] event reporting
    /// [`Lifecycle::Closed`] numbered after the authority event.
    pub fn validate(&self) -> Result<(), InvalidCloseTransactionError> {
        if self.schema_version != CLOSE_TRANSACTION_SCHEMA_VERSION || self.updated_at_ms < 0 {
            return Err(InvalidCloseTransactionError);
        }
        self.authority_event
            .validate()
            .map_err(|_| InvalidCloseTransactionError)?;
        if self.authority_event.kind != HostEvent::AuthorityRevoked {
            return Err(InvalidCloseTransactionError);
        }
        if let Some(event) = &self.lifecycle_event {
            event.validate().map_err(|_| InvalidCloseTransactionError)?;
            if event.kind != HostEvent::Lifecycle
                || event.lifecycle != Lifecycle::Closed
                || event.id <= self.authority_event.id
            {
                return Err(InvalidCloseTransactionError);
            }
        }
        Ok(())
    }
}

const fn default_authority_schema_version() -> u16 {
    AUTHORITY_SCHEMA_VERSION
}

/// What a session's authority looks like, as a store writes it down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityWire {
    /// The version this was written under.
    #[serde(default = "default_authority_schema_version")]
    pub schema_version: u16,
    /// The session the authority belongs to.
    pub session_id: SessionId,
    /// What was granted.
    pub grant: AuthorityGrant,
    /// What a caller must show to act as this grant's holder.
    pub verifier: CheckpointChecksum,
    /// Whether this authority has been taken back.
    pub revoked: bool,
}

const fn default_owner_catalog_authority_schema_version() -> u16 {
    OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION
}

/// What a session's authority looks like, as the owner catalog records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerCatalogAuthorityWire {
    /// The version this was written under.
    #[serde(default = "default_owner_catalog_authority_schema_version")]
    pub schema_version: u16,
    /// Whose the session is.
    pub principal: OwnerCatalogPrincipal,
    /// Which side of the session holds the authority.
    pub actor: ActorRole,
    /// What a caller must show to act as this authority's holder.
    pub verifier: CheckpointChecksum,
}

#[cfg(test)]
mod tests;
