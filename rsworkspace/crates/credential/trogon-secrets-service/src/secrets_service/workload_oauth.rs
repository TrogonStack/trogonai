use std::sync::Arc;
use std::time::SystemTime;

use tokio_util::sync::CancellationToken;
use trogon_std::fs::SystemFs;

use crate::broker::{self, BrokerStartupError};
use crate::broker_material::{UnavailableClientAuthentication, ValidityPolicy};
use crate::constants::RELEASE_TTL_BOUND;
use crate::provider_grants::{ProviderGrantEffects, ReqwestProviderHttp};
use crate::{SecretsService, SecretsServiceError};

use super::NoSessionAuthority;

mod constants;

use constants::ACCESS_EXPIRY_SKEW;

impl SecretsService {
    /// Serves stored public-client OAuth through the configured protected
    /// broker histories and OpenBao key and material scopes. Session grants
    /// and refreshes requiring private client authentication fail closed.
    pub async fn run_with_configured_workload_oauth(
        self,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError> {
        if !self.config.broker.enabled {
            return Err(BrokerStartupError::WorkloadOAuthBrokerDisabled.into());
        }
        let broker = Box::pin(broker::prepare(&self.config, &self.sources)).await?;
        let connector = broker.connector_startup()?;
        connector.require_onboarding_configuration()?;
        let effects = ProviderGrantEffects::new(
            ReqwestProviderHttp::new().map_err(BrokerStartupError::OAuthTransport)?,
            SystemTime::now,
        );
        let inputs = connector.configured_stored_oauth_inputs(
            Arc::new(SystemFs),
            UnavailableClientAuthentication,
            effects,
            ValidityPolicy::new(RELEASE_TTL_BOUND, ACCESS_EXPIRY_SKEW),
        )?;
        Box::pin(self.run_stored_oauth(broker, NoSessionAuthority, inputs, shutdown)).await
    }
}
