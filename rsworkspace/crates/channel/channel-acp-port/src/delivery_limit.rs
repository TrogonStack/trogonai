#[cfg(test)]
mod tests;

use std::num::NonZeroI64;

/// How many deliveries a consumer allows a message, read from the consumer
/// itself so the bridge and JetStream cannot disagree about which delivery is
/// the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryLimit {
    /// JetStream redelivers forever, so no delivery is ever the last.
    Unlimited,
    /// JetStream gives up after this many deliveries.
    At(NonZeroI64),
}

impl DeliveryLimit {
    /// From a consumer's `max_deliver`, where JetStream spells "no limit" as
    /// any value below 1.
    pub fn from_max_deliver(max_deliver: i64) -> Self {
        NonZeroI64::new(max_deliver)
            .filter(|limit| limit.get() > 0)
            .map_or(Self::Unlimited, Self::At)
    }

    /// Whether a message delivered this many times will not be delivered again.
    pub fn is_last(self, delivered: i64) -> bool {
        match self {
            Self::Unlimited => false,
            Self::At(limit) => delivered >= limit.get(),
        }
    }
}
