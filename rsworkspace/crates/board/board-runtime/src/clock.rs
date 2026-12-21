use anyhow::Result;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn clock_ms() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?)
}
