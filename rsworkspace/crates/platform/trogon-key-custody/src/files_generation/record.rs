use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use bytes::Bytes;
use trogon_sealing::{DataKeyRef, Generation, SealingUnits, SeriesId, ShareWraps};
use trogonai_key_custody_proto::sealing::v1::{self as wire, FilesGenerationRecord, files_generation_record};

use super::FilesGenerationError;
use super::constants::{MAX_GENERATION_AGE, MAX_TIMESTAMP_SECONDS};

/// Current generation for a Files series sealed from creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesGeneration {
    key_ref: DataKeyRef,
    wraps: ShareWraps,
    created_at: SystemTime,
    reserved: SealingUnits,
    last_reserved_at: SystemTime,
}

impl FilesGeneration {
    pub(super) fn new(
        key_ref: DataKeyRef,
        wraps: ShareWraps,
        created_at: SystemTime,
        reserved: SealingUnits,
        last_reserved_at: SystemTime,
    ) -> Result<Self, FilesGenerationError> {
        validate_time(created_at, last_reserved_at)?;
        Ok(Self {
            key_ref,
            wraps,
            created_at,
            reserved,
            last_reserved_at,
        })
    }

    pub fn key_ref(&self) -> &DataKeyRef {
        &self.key_ref
    }

    pub fn wraps(&self) -> &ShareWraps {
        &self.wraps
    }

    pub fn created_at(&self) -> SystemTime {
        self.created_at
    }

    pub fn reserved(&self) -> SealingUnits {
        self.reserved
    }

    pub(super) fn successor(&self) -> Result<Generation, FilesGenerationError> {
        self.key_ref
            .generation()
            .get()
            .checked_add(1)
            .and_then(|next| Generation::new(next).ok())
            .ok_or(FilesGenerationError::GenerationExhausted)
    }

    pub(super) fn try_reserve(&mut self, units: SealingUnits, now: SystemTime) -> Result<bool, FilesGenerationError> {
        validate_time(self.last_reserved_at, now)?;
        let age = now
            .duration_since(self.created_at)
            .map_err(|_| FilesGenerationError::Clock)?;
        let Ok(total) = self.reserved.checked_add(units) else {
            return Ok(false);
        };
        if age >= MAX_GENERATION_AGE {
            return Ok(false);
        }
        self.reserved = total;
        self.last_reserved_at = now;
        Ok(true)
    }

    pub(super) fn encode(&self) -> Bytes {
        Bytes::from(
            FilesGenerationRecord {
                key_ref: wire::DataKeyRef::from(&self.key_ref).into(),
                wrapped_deks: (&self.wraps).into(),
                created_at: Timestamp::from(self.created_at).into(),
                reserved_units: self.reserved.get(),
                sealing_state: files_generation_record::SealingState::Sealed.into(),
                cutover: files_generation_record::Cutover::AtCreation.into(),
                last_reserved_at: Timestamp::from(self.last_reserved_at).into(),
            }
            .encode_to_vec(),
        )
    }

    pub(super) fn decode(series: &SeriesId, bytes: &[u8]) -> Result<Self, FilesGenerationError> {
        let wire = FilesGenerationRecord::decode_from_slice(bytes).map_err(|_| FilesGenerationError::Corrupt)?;
        if wire.sealing_state != files_generation_record::SealingState::Sealed
            || wire.cutover != files_generation_record::Cutover::AtCreation
        {
            return Err(FilesGenerationError::Corrupt);
        }
        let key_ref = wire
            .key_ref
            .as_option()
            .and_then(|key_ref| DataKeyRef::try_from(key_ref).ok())
            .filter(|key_ref| key_ref.series_id() == series)
            .ok_or(FilesGenerationError::Corrupt)?;
        let wraps = ShareWraps::try_from(wire.wrapped_deks.as_slice()).map_err(|_| FilesGenerationError::Corrupt)?;
        validate_wraps(&wraps).map_err(|_| FilesGenerationError::Corrupt)?;
        let reserved = SealingUnits::new(wire.reserved_units).map_err(|_| FilesGenerationError::Corrupt)?;
        let created_at = wire
            .created_at
            .as_option()
            .and_then(parse_time)
            .ok_or(FilesGenerationError::Corrupt)?;
        let last_reserved_at = wire
            .last_reserved_at
            .as_option()
            .and_then(parse_time)
            .ok_or(FilesGenerationError::Corrupt)?;
        let generation = Self::new(key_ref, wraps, created_at, reserved, last_reserved_at)
            .map_err(|_| FilesGenerationError::Corrupt)?;
        // Re-encoding the domain value drops nested unknown fields preserved by buffa types.
        if generation.encode().as_ref() != bytes {
            return Err(FilesGenerationError::Corrupt);
        }
        Ok(generation)
    }
}

pub(super) fn validate_wraps(wraps: &ShareWraps) -> Result<(), FilesGenerationError> {
    match wraps.as_slice() {
        [_] => Ok(()),
        [platform, customer] if platform.kek_ref() != customer.kek_ref() => Ok(()),
        _ => Err(FilesGenerationError::Wraps),
    }
}

fn parse_time(value: &Timestamp) -> Option<SystemTime> {
    let seconds = u64::try_from(value.seconds).ok()?;
    let nanos = u32::try_from(value.nanos).ok()?;
    if seconds > MAX_TIMESTAMP_SECONDS || nanos >= 1_000_000_000 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
}

fn validate_time(earliest: SystemTime, now: SystemTime) -> Result<(), FilesGenerationError> {
    let elapsed = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| FilesGenerationError::Clock)?;
    if earliest < UNIX_EPOCH || now < earliest || elapsed.as_secs() > MAX_TIMESTAMP_SECONDS {
        return Err(FilesGenerationError::Clock);
    }
    Ok(())
}
