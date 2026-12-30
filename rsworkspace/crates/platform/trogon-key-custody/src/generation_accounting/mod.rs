//! Shared durable sealing-generation accounting for Files, Session, and journal series.

mod constants;
mod entry;
mod profile;
mod store;

pub(crate) use constants::MINIMUM_REPLICAS;
pub use constants::SEALING_DATA_KEYS_BUCKET;
#[cfg(test)]
pub(crate) use constants::{MAX_CAS_ATTEMPTS, RECORD_LIMIT};
pub(crate) use entry::{EntryError, GenerationEntry, parse_time, validate_wraps};
pub(crate) use profile::is_durable;
#[cfg(test)]
pub(crate) use store::retry_on_conflict;
pub(crate) use store::{
    AccountingStore, GenerationCustody, StoreError, files_series_key, session_series_key, stream_series_key,
};
