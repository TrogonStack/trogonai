use std::time::Duration;

use super::constants::{MAX_LIFETIME, MIN_LIFETIME};

/// Accepts a protobuf duration already decoded into a native [`Duration`].
pub(crate) fn grant_lifetime_secs(lifetime: Duration) -> Option<Duration> {
    if lifetime < MIN_LIFETIME || lifetime > MAX_LIFETIME {
        None
    } else {
        Some(lifetime)
    }
}
