use std::time::{Duration, SystemTime, UNIX_EPOCH};

use trogon_sealing::{DataKeyRef, Generation, SealingUnits, ShareWraps};

use super::constants::{MAX_GENERATION_AGE, MAX_KEK_REF_BYTES, MAX_TIMESTAMP_SECONDS, MAX_WRAPPED_DEK_BYTES};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryError {
    Clock,
    GenerationExhausted,
    Wraps,
}

/// Current generation accounting for one sealed-from-creation series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GenerationEntry {
    key_ref: DataKeyRef,
    wraps: ShareWraps,
    created_at: SystemTime,
    reserved: SealingUnits,
    last_reserved_at: SystemTime,
}

impl GenerationEntry {
    pub(crate) fn new(
        key_ref: DataKeyRef,
        wraps: ShareWraps,
        created_at: SystemTime,
        reserved: SealingUnits,
        last_reserved_at: SystemTime,
    ) -> Result<Self, EntryError> {
        validate_time(created_at, last_reserved_at)?;
        Ok(Self {
            key_ref,
            wraps,
            created_at,
            reserved,
            last_reserved_at,
        })
    }

    pub(crate) fn key_ref(&self) -> &DataKeyRef {
        &self.key_ref
    }

    pub(crate) fn wraps(&self) -> &ShareWraps {
        &self.wraps
    }

    pub(crate) fn created_at(&self) -> SystemTime {
        self.created_at
    }

    pub(crate) fn reserved(&self) -> SealingUnits {
        self.reserved
    }

    pub(crate) fn last_reserved_at(&self) -> SystemTime {
        self.last_reserved_at
    }

    pub(crate) fn successor(&self) -> Result<Generation, EntryError> {
        self.key_ref
            .generation()
            .get()
            .checked_add(1)
            .and_then(|next| Generation::new(next).ok())
            .ok_or(EntryError::GenerationExhausted)
    }

    pub(crate) fn try_reserve(&mut self, units: SealingUnits, now: SystemTime) -> Result<bool, EntryError> {
        validate_time(self.last_reserved_at, now)?;
        let age = now.duration_since(self.created_at).map_err(|_| EntryError::Clock)?;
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
}

pub(crate) fn validate_wraps(wraps: &ShareWraps) -> Result<(), EntryError> {
    if wraps.as_slice().iter().any(|wrap| {
        wrap.kek_ref().as_str().len() > MAX_KEK_REF_BYTES || wrap.wrapped_dek().as_bytes().len() > MAX_WRAPPED_DEK_BYTES
    }) {
        return Err(EntryError::Wraps);
    }
    match wraps.as_slice() {
        [_] => Ok(()),
        [platform, customer] if platform.kek_ref() != customer.kek_ref() => Ok(()),
        _ => Err(EntryError::Wraps),
    }
}

pub(crate) fn parse_time(seconds: i64, nanos: i32) -> Option<SystemTime> {
    let seconds = u64::try_from(seconds).ok()?;
    let nanos = u32::try_from(nanos).ok()?;
    if seconds > MAX_TIMESTAMP_SECONDS || nanos >= 1_000_000_000 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::new(seconds, nanos))
}

fn validate_time(earliest: SystemTime, now: SystemTime) -> Result<(), EntryError> {
    let elapsed = now.duration_since(UNIX_EPOCH).map_err(|_| EntryError::Clock)?;
    if earliest < UNIX_EPOCH || now < earliest || elapsed.as_secs() > MAX_TIMESTAMP_SECONDS {
        return Err(EntryError::Clock);
    }
    Ok(())
}
