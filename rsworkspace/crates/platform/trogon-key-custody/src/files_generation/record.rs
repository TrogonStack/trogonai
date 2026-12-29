use std::time::SystemTime;

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use bytes::Bytes;
#[cfg(test)]
use trogon_sealing::Generation;
use trogon_sealing::{DataKeyRef, SealingUnits, SeriesId, ShareWraps};
use trogonai_proto::sealing::v1::{self as wire, FilesGenerationRecord, files_generation_record};

use super::FilesGenerationError;
use crate::generation_accounting::{EntryError, GenerationEntry, StoreError, parse_time, validate_wraps};

/// Current generation for a Files series sealed from creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesGeneration {
    entry: GenerationEntry,
}

impl FilesGeneration {
    #[cfg(test)]
    pub(super) fn new(
        key_ref: DataKeyRef,
        wraps: ShareWraps,
        created_at: SystemTime,
        reserved: SealingUnits,
        last_reserved_at: SystemTime,
    ) -> Result<Self, FilesGenerationError> {
        Ok(Self {
            entry: GenerationEntry::new(key_ref, wraps, created_at, reserved, last_reserved_at)?,
        })
    }

    pub(crate) fn from_entry(entry: GenerationEntry) -> Self {
        Self { entry }
    }

    pub fn key_ref(&self) -> &DataKeyRef {
        self.entry.key_ref()
    }

    pub fn wraps(&self) -> &ShareWraps {
        self.entry.wraps()
    }

    pub fn created_at(&self) -> SystemTime {
        self.entry.created_at()
    }

    pub fn reserved(&self) -> SealingUnits {
        self.entry.reserved()
    }

    #[cfg(test)]
    pub(super) fn successor(&self) -> Result<Generation, FilesGenerationError> {
        Ok(self.entry.successor()?)
    }

    #[cfg(test)]
    pub(super) fn try_reserve(&mut self, units: SealingUnits, now: SystemTime) -> Result<bool, FilesGenerationError> {
        Ok(self.entry.try_reserve(units, now)?)
    }

    #[cfg(test)]
    pub(super) fn encode(&self) -> Bytes {
        encode_entry(&self.entry)
    }

    #[cfg(test)]
    pub(super) fn decode(series: &SeriesId, bytes: &[u8]) -> Result<Self, FilesGenerationError> {
        Ok(Self::from_entry(decode_entry(series, bytes)?))
    }
}

pub(super) fn encode_entry(entry: &GenerationEntry) -> Bytes {
    Bytes::from(
        FilesGenerationRecord {
            key_ref: wire::DataKeyRef::from(entry.key_ref()).into(),
            wrapped_deks: Vec::from(entry.wraps()),
            created_at: Timestamp::from(entry.created_at()).into(),
            reserved_units: entry.reserved().get(),
            sealing_state: files_generation_record::SealingState::Sealed.into(),
            cutover: files_generation_record::Cutover::AtCreation.into(),
            last_reserved_at: Timestamp::from(entry.last_reserved_at()).into(),
        }
        .encode_to_vec(),
    )
}

pub(super) fn decode_entry(series: &SeriesId, bytes: &[u8]) -> Result<GenerationEntry, StoreError> {
    let wire = FilesGenerationRecord::decode_from_slice(bytes).map_err(|_| StoreError::Corrupt)?;
    if wire.sealing_state != files_generation_record::SealingState::Sealed
        || wire.cutover != files_generation_record::Cutover::AtCreation
    {
        return Err(StoreError::Corrupt);
    }
    let key_ref = wire
        .key_ref
        .as_option()
        .and_then(|key_ref| DataKeyRef::try_from(key_ref).ok())
        .filter(|key_ref| key_ref.series_id() == series)
        .ok_or(StoreError::Corrupt)?;
    let wraps = ShareWraps::try_from(wire.wrapped_deks.as_slice()).map_err(|_| StoreError::Corrupt)?;
    validate_wraps(&wraps).map_err(|_| StoreError::Corrupt)?;
    let reserved = SealingUnits::new(wire.reserved_units).map_err(|_| StoreError::Corrupt)?;
    let created_at = wire
        .created_at
        .as_option()
        .and_then(|value| parse_time(value.seconds, value.nanos))
        .ok_or(StoreError::Corrupt)?;
    let last_reserved_at = wire
        .last_reserved_at
        .as_option()
        .and_then(|value| parse_time(value.seconds, value.nanos))
        .ok_or(StoreError::Corrupt)?;
    let entry = GenerationEntry::new(key_ref, wraps, created_at, reserved, last_reserved_at)
        .map_err(|_| StoreError::Corrupt)?;
    // Re-encoding the domain value drops nested unknown fields preserved by buffa types.
    if encode_entry(&entry).as_ref() != bytes {
        return Err(StoreError::Corrupt);
    }
    Ok(entry)
}

impl From<EntryError> for FilesGenerationError {
    fn from(error: EntryError) -> Self {
        match error {
            EntryError::Clock => Self::Clock,
            EntryError::GenerationExhausted => Self::GenerationExhausted,
            EntryError::Wraps => Self::Wraps,
        }
    }
}

impl From<StoreError> for FilesGenerationError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Configuration => Self::Configuration,
            StoreError::StreamChanged => Self::StreamChanged,
            StoreError::Stream(error) => Self::Stream(error),
            StoreError::Read(error) => Self::Read(error),
            StoreError::Missing => Self::Missing,
            StoreError::AlreadyInitialized => Self::AlreadyInitialized,
            StoreError::Tombstone => Self::Tombstone,
            StoreError::Corrupt => Self::Corrupt,
            StoreError::Clock => Self::Clock,
            StoreError::GenerationExhausted => Self::GenerationExhausted,
            StoreError::Custody(error) => Self::Custody(error),
            StoreError::Wraps => Self::Wraps,
            StoreError::Write(error) => Self::Write(error),
            StoreError::Contended => Self::Contended,
            StoreError::Units => Self::Units,
            StoreError::Series => Self::Series,
        }
    }
}
