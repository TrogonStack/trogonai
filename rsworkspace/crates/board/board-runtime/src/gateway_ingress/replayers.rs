//! The registry the store uses to reach the ingress runtimes that consume
//! each integration, so a poison replay runs through the runtime that owns
//! the integration's translator and executor.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, Weak};

use anyhow::Result;
use board_domain::gateway_ingress::{GatewayIntegration, GatewayPoisonReplayOutcome};

use crate::access::Caller;

/// The operator asking for a poison replay. Board grants may come from
/// groups and profiles that differ per Board, so the replay asks for the
/// operator's caller on each Board the delivery writes to, the same way a
/// binding change does.
#[async_trait::async_trait]
pub trait GatewayReplayOperator: Send + Sync {
    /// The operator as a tenant member, which must hold the tenant
    /// management role to manage poison records.
    fn tenant_caller(&self) -> &Caller;

    /// The operator on `board`, or `None` when the operator has no access to
    /// it.
    async fn board_caller(&self, board: &str) -> Result<Option<Caller>>;
}

/// Replays one poison record through the runtime that consumes its
/// integration.
#[async_trait::async_trait]
pub(crate) trait GatewayDeliveryReplay: Send + Sync {
    async fn replay(
        &self,
        operator: &dyn GatewayReplayOperator,
        integration: &GatewayIntegration,
        delivery_id: &str,
        recorded_at_ms: Option<u64>,
    ) -> Result<GatewayPoisonReplayOutcome>;
}

/// The replayers of the ingress runtimes running against one tenant store,
/// by the integration each consumes. Entries are weak: a runtime's replayer
/// stops answering once its `GatewayIngressHandle` is dropped. Several
/// runtimes may consume one integration, so each keeps its own entry and a
/// replay goes through the first one still running.
#[derive(Clone, Default)]
pub(crate) struct GatewayReplayers(Arc<RwLock<BTreeMap<GatewayIntegration, ReplayerEntries>>>);

/// The entries registered for one integration, oldest first.
type ReplayerEntries = Vec<Weak<dyn GatewayDeliveryReplay>>;

impl GatewayReplayers {
    pub(super) fn register(&self, integration: GatewayIntegration, replayer: &Arc<dyn GatewayDeliveryReplay>) {
        let mut replayers = self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        replayers.retain(|_, entries| {
            entries.retain(|entry| entry.strong_count() > 0);
            !entries.is_empty()
        });
        let entries = replayers.entry(integration).or_default();
        let replayer = Arc::downgrade(replayer);
        if !entries.iter().any(|entry| entry.ptr_eq(&replayer)) {
            entries.push(replayer);
        }
    }

    pub(crate) fn get(&self, integration: &GatewayIntegration) -> Option<Arc<dyn GatewayDeliveryReplay>> {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(integration)?
            .iter()
            .find_map(Weak::upgrade)
    }
}

/// No running gateway ingress runtime on this server consumes the
/// integration, so its poison records cannot be replayed here.
#[derive(Debug, thiserror::Error)]
#[error("no running gateway ingress consumes integration {0}")]
pub struct GatewayIntegrationNotConsumedError(pub GatewayIntegration);
