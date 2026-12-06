use std::sync::Arc;

use crate::K8sWorkerProvider;
use async_nats::Message;
use futures::future::OptionFuture;
use tracing::{info, warn};
use trogon_sandbox_contract::LeaseId;

use crate::{K8sTerminals, extract_cancel_lease_id};

/// Closes the terminals of the lease a cancel subject names, cancels it, and forgets its grant so a reused id
/// launches afresh.
pub(crate) async fn handle_cancel(msg: Message, provider: Arc<K8sWorkerProvider>, terminals: Arc<K8sTerminals>) {
    let lease = extract_cancel_lease_id(msg.subject.as_str());
    OptionFuture::from(lease.map(|lease_id| cancel_lease(lease_id, provider, terminals))).await;
}

async fn cancel_lease(lease_id: LeaseId, provider: Arc<K8sWorkerProvider>, terminals: Arc<K8sTerminals>) {
    let _gate = provider.authority_gate(&lease_id).lock_owned().await;
    if let Some(store) = &provider.dispatch_store {
        match store.assignment(&lease_id) {
            Ok(None) => {}
            Ok(Some(_)) => return,
            Err(error) => {
                warn!(%error, %lease_id, "cannot verify legacy cancel ownership");
                return;
            }
        }
    }
    terminals.close_lease(&lease_id).await;
    match provider.cancel_locked(&lease_id).await {
        Ok(()) => {
            info!(lease_id = %lease_id, "lease released");
        }
        Err(error) => warn!(lease_id = %lease_id, %error, "cancel failed"),
    }
}
