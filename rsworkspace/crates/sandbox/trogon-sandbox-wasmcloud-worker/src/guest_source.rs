use async_trait::async_trait;
use trogon_sandbox_contract::OciImageRef;

use crate::{FetchedGuest, GuestSourceError};

/// Where a lease's guest component comes from. The pipeline depends on this trait, so tests can
/// serve a fixture instead of reaching a registry.
#[async_trait]
pub trait GuestSource: Send + Sync {
    async fn fetch(&self, image: &OciImageRef) -> Result<FetchedGuest, GuestSourceError>;
}
