use std::sync::Arc;
use std::time::SystemTime;

use tokio_util::sync::CancellationToken;
use trogon_connector_control::operator_admission::ActionAuthority;
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;

use crate::account_identity::AccountIdentityProbeSealer;
use crate::broker::startup::{ConnectorAuthoritiesError, NativeConnectorExchangeInputs, NativeConnectorExchangeRoute};
use crate::broker::{self, BrokerStartupError};
use crate::broker_material::{UnavailableClientAuthentication, ValidityPolicy};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::provider_app_client_authentication::UnavailableCodeExchangeAuthenticationContext;
use crate::provider_grants::{ProviderGrantEffects, ReqwestProviderHttp};
use crate::stage_custody::material_adapter::{StageMaterialAdapter, StagePromotionContextSource};
use crate::{SecretsService, SecretsServiceError};

impl SecretsService {
    /// Assembles a registered public OAuth client from the service's protected
    /// histories, key authority, callback pins and scoped OpenBao settings.
    /// The host owns project authorization, live credential assignment and probe keys.
    pub async fn run_with_gateway_public_oauth<P, X>(
        self,
        route: NativeConnectorExchangeRoute,
        people: Arc<dyn ActionAuthority>,
        promotion: P,
        probe_sealer: X,
        validity: ValidityPolicy,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        P: StagePromotionContextSource + Clone + 'static,
        X: AccountIdentityProbeSealer,
    {
        if !self.config.broker.enabled {
            return Err(BrokerStartupError::GatewayBrokerDisabled.into());
        }
        let broker = Box::pin(broker::prepare(&self.config, &self.sources)).await?;
        let startup = broker.connector_startup()?;
        startup.require_onboarding_configuration()?;
        let fs = Arc::new(SystemFs);
        let effects = ProviderGrantEffects::new(
            ReqwestProviderHttp::new().map_err(BrokerStartupError::OAuthTransport)?,
            SystemTime::now,
        );
        let inputs = startup.configured_stored_oauth_inputs(
            fs.clone(),
            UnavailableClientAuthentication,
            effects.clone(),
            validity,
        )?;
        let client = trogon_nats::connect(&self.config.nats, NATS_CONNECT_TIMEOUT)
            .await
            .map_err(SecretsServiceError::Connect)?;
        let js = async_nats::jetstream::new(client);
        let authority = Box::pin(startup.open_promotion_authority(&js, promotion))
            .await
            .map_err(BrokerStartupError::from)?;
        let stores =
            Box::pin(startup.open_stage_token_set_material(&self.config, self.sources.approle.clone())).await?;
        let envelope = Box::pin(startup.open_configured_token_set_envelope(fs.clone())).await?;
        let material = StageMaterialAdapter::new(
            stores.creator.clone(),
            stores.material.clone(),
            stores.material.clone(),
            stores.destroyer.clone(),
            envelope.clone(),
            envelope,
            authority,
        );
        let custody = Box::pin(startup.open_native_custody(
            &js,
            route.tenant.clone(),
            route.parent.clone(),
            material,
            probe_sealer,
            fs.as_ref(),
        ))
        .await
        .map_err(BrokerStartupError::from)?;
        let lifecycle = custody.exchange_stage().ok_or(BrokerStartupError::from(
            ConnectorAuthoritiesError::MissingStageAuthorities,
        ))?;
        let stage = Box::pin(startup.open_configured_stage_dispatcher(
            route.tenant.clone(),
            route.parent.clone(),
            &stores,
            fs.clone(),
            lifecycle,
        ))
        .await?;
        let exchange = Box::pin(startup.open_code_exchange(
            route,
            &self.config.xkey_seed,
            &self.sources.sealer,
            &SystemEnv,
            fs.as_ref(),
            NativeConnectorExchangeInputs {
                client_authentication: UnavailableClientAuthentication,
                authentication_context: UnavailableCodeExchangeAuthenticationContext,
                effects,
                stage,
            },
        ))
        .await
        .map_err(BrokerStartupError::from)?;
        Box::pin(self.run_with_gateway_stored_oauth_and_exchange(broker, people, inputs, custody, exchange, shutdown))
            .await
    }
}
