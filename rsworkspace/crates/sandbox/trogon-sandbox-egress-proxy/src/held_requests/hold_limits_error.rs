use super::constants::MAX_HOLD_TIMEOUT;

#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum HoldLimitsError {
    #[error("a hold must last between 1 ms and {} s", MAX_HOLD_TIMEOUT.as_secs())]
    Timeout,
    #[error("at least one request must be holdable")]
    NoHolds,
}
