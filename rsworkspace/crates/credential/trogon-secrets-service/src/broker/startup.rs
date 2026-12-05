//! Production assembly for the native Credential Broker.
//!
//! The broker serves only when the operator enables it and names a restore
//! fence in a JetStream context governed separately from the broker
//! histories. Every authority the repository does not own remains an
//! explicit fail-closed port; there is no permissive production default.

use std::future::Future;
use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream::{self, Context};
use tokio_util::sync::CancellationToken;
use trogon_nats::ConnectError;

use super::admission::{NativeAdmission, UnavailableFacts};
use super::custody_runtime::CustodyRuntime;
use super::ports::{BrokerAdmission, CustodyAdmission, CustodyMaterial, KeyPolicy};
use super::store::{BrokerStoreConfig, RestoreFence, RestoreFenceError};
use super::{BrokerRuntime, BrokerStores, CommittedCustody};
use crate::broker_nats::{self, BrokerNatsError};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::{AdmissionLimit, ReleaseSources, ServiceConfig, StaticTenantOwners};

/// Live authorities assembled against the broker's protected histories.
pub struct NativeBrokerPorts<A, C, M, K> {
    pub admission: A,
    pub custody_admission: C,
    pub material: M,
    pub key_policy: K,
}

/// The operator-supplied parts of a broker that are not request authority.
pub struct NativeBroker {
    stores: BrokerStoreConfig,
    restore_fence: RestoreFence,
    tenants: StaticTenantOwners,
}

impl NativeBroker {
    pub fn new(stores: BrokerStoreConfig, restore_fence: RestoreFence, tenants: StaticTenantOwners) -> Self {
        Self {
            stores,
            restore_fence,
            tenants,
        }
    }

    /// Opens the protected stores and serves the runtime on `client`.
    pub(crate) async fn serve(
        self,
        client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
    ) -> Result<(), BrokerNatsError> {
        self.serve_with_ports(client, limit, shutdown, |_, _| async {
            Ok(NativeBrokerPorts {
                admission: NativeAdmission::new(
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                ),
                custody_admission: UnavailableFacts,
                material: UnavailableFacts,
                key_policy: UnavailableFacts,
            })
        })
        .await
    }

    pub(crate) async fn serve_with_ports<A, C, M, K, F>(
        self,
        client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        assemble: impl FnOnce(Context, BrokerStores) -> F,
    ) -> Result<(), BrokerNatsError>
    where
        A: BrokerAdmission + 'static,
        A::Lease: 'static,
        C: CustodyAdmission + 'static,
        M: CustodyMaterial + 'static,
        K: KeyPolicy + 'static,
        F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
    {
        let startup = async {
            let jetstream = jetstream::new(client.clone());
            let stores = BrokerStores::open(jetstream.clone(), self.stores).await?;
            let ports = assemble(jetstream, stores.clone()).await?;
            Ok::<_, BrokerNatsError>((stores, ports))
        };
        let (
            stores,
            NativeBrokerPorts {
                admission,
                custody_admission,
                material,
                key_policy,
            },
        ) = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = startup => result?,
        };
        let key_policy = Arc::new(key_policy);
        let custody = CustodyRuntime::new(stores.custody, custody_admission, material, Arc::clone(&key_policy));
        let custody = CommittedCustody::new(stores.acquisition.clone(), custody);
        let runtime = BrokerRuntime::new(
            stores.acquisition,
            admission,
            custody,
            key_policy,
            self.tenants,
            self.restore_fence,
        );
        broker_nats::serve(client, Arc::new(runtime), limit, shutdown).await
    }
}

/// Why the operator's broker configuration could not be assembled.
#[derive(Debug, thiserror::Error)]
pub enum BrokerStartupError {
    #[error("the broker is enabled without a restore-fence NATS connection")]
    RestoreNotConfigured,
    #[error("could not connect to the restore-fence NATS")]
    RestoreConnect(#[source] ConnectError),
    #[error("could not open the independently governed restore fence")]
    RestoreFence(#[source] RestoreFenceError),
}

/// Reads the operator's restore-fence authority before the service starts.
///
/// The bucket is never created here: the restore operator provisions and
/// advances it outside the broker history restore set.
pub async fn prepare(config: &ServiceConfig, sources: &ReleaseSources) -> Result<NativeBroker, BrokerStartupError> {
    let restore = config
        .broker
        .restore_nats
        .clone()
        .ok_or(BrokerStartupError::RestoreNotConfigured)?;
    let client = trogon_nats::connect(&restore, NATS_CONNECT_TIMEOUT)
        .await
        .map_err(BrokerStartupError::RestoreConnect)?;
    let restore_fence = RestoreFence::open(&async_nats::jetstream::new(client))
        .await
        .map_err(BrokerStartupError::RestoreFence)?;
    Ok(NativeBroker::new(
        config.broker.stores.clone(),
        restore_fence,
        sources.tenant_owners.clone(),
    ))
}

#[cfg(test)]
mod tests;
