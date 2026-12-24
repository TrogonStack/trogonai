//! Gateway HTTP pool handle stored by the application runtime.

use std::sync::Arc;

/// Process-long pooled HTTP client for gateway chat traffic.
pub trait GatewayHttpPool: Send + Sync + std::fmt::Debug {
    /// Spawns a best-effort connection warmer, at most once per pool.
    fn warm_async(self: Arc<Self>, url: &str);
}
