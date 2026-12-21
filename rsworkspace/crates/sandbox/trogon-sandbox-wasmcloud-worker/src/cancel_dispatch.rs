use std::sync::Arc;

use async_nats::Message;
use tracing::{error, warn};
use trogon_sandbox_protocol::{Provider, RedispatchGuard};

use crate::extract_cancel_lease_id;

/// Forgets the grant of the lease a cancel subject names, so a reused id launches afresh, and
/// cancels the lease. A subject that names no lease cancels nothing and is reported at error.
pub(crate) async fn handle_cancel(msg: Message, provider: Arc<dyn Provider>, grants: Arc<RedispatchGuard>) {
    let Some(id) = extract_cancel_lease_id(msg.subject.as_str()) else {
        error!(subject = %msg.subject, "refusing to cancel: the subject names no lease");
        return;
    };
    grants.forget(&id);
    if let Err(error) = provider.cancel(&id).await {
        warn!(lease_id = %id, %error, "cancel failed");
    }
}
