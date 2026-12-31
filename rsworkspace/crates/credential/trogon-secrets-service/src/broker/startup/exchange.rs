use trogon_connector_control::consent_redirect::{AuthorizationMetadataSource, PinnedAuthorizationMetadata};
use trogon_service_config::SecretReference;
use trogon_std::env::ReadEnv;
use trogon_std::{ReadFile, SystemClock};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ProjectResourceParent, ProviderAppRef, provider_app_parent,
};

use crate::authorization_code_custody::{
    AuthorizationCodeAdmission, AuthorizationCodeEffect, AuthorizationCodeStage, ConnectorCodeExchangeProfileSource,
    NativeCodeExchange, OAuthExchangeStateBinder, XkeySealedCodeOpener, XkeySealedVerifierOpener,
    connector_native_code_exchange,
};
use crate::broker_material::ClientAuthenticationSource;
use crate::capsule::{CapsuleCipher, RegisteredCapsuleAdmission, StaticCapsuleRegistry};
use crate::provider_app_client_authentication::CodeExchangeAuthenticationContextSource;
use crate::{TenantAccount, XkeySealer};

use super::{ConnectorAuthoritiesError, NativeConnectorStartup};

/// One operator-selected Connector exchange route.
pub struct NativeConnectorExchangeRoute {
    pub tenant: TenantAccount,
    pub parent: ProjectResourceParent,
    pub provider_app: ProviderAppRef,
}

/// Owner-supplied provider and stage ports for the configured route.
pub struct NativeConnectorExchangeInputs<M, C, E, S> {
    pub client_authentication: M,
    pub authentication_context: C,
    pub effects: E,
    pub stage: S,
}

/// The matching PKCE and code-exchange authorities for the combined service.
pub struct NativeConnectorExchange<A, E, S> {
    pub capsule_admission: RegisteredCapsuleAdmission<StaticCapsuleRegistry>,
    pub capsule_cipher: CapsuleCipher,
    pub exchange: NativeCodeExchange<A, XkeySealedCodeOpener, XkeySealedVerifierOpener, OAuthExchangeStateBinder, E, S>,
}

impl NativeConnectorStartup {
    /// Opens the route's pinned callback and existing protected histories before serving.
    pub async fn open_code_exchange<M, C, E, S>(
        &self,
        route: NativeConnectorExchangeRoute,
        service_key: &SecretReference,
        service_sealer: &XkeySealer,
        env: &impl ReadEnv,
        fs: &impl ReadFile,
        inputs: NativeConnectorExchangeInputs<M, C, E, S>,
    ) -> Result<NativeConnectorExchange<impl AuthorizationCodeAdmission + 'static, E, S>, ConnectorAuthoritiesError>
    where
        M: ClientAuthenticationSource + 'static,
        C: CodeExchangeAuthenticationContextSource + 'static,
        E: AuthorizationCodeEffect,
        S: AuthorizationCodeStage,
    {
        let app_scope = route
            .provider_app
            .resource_parent
            .as_option()
            .and_then(|app| app.scope.as_ref());
        match app_scope {
            Some(provider_app_parent::Scope::Platform(_)) => {}
            Some(provider_app_parent::Scope::Project(project)) if project.as_ref() == &route.parent => {}
            _ => return Err(ConnectorAuthoritiesError::InvalidOAuthCallbacks),
        }
        let mut callbacks = self.oauth_callbacks()?;
        callbacks.services = callbacks
            .services
            .for_tenant(&route.tenant)
            .map_err(|_| ConnectorAuthoritiesError::MissingOAuthCallbacks)?;
        let metadata = callbacks
            .metadata
            .authorization_metadata(&route.provider_app)
            .await
            .map_err(|_| ConnectorAuthoritiesError::MissingOAuthCallbacks)?;
        let state_ring = callbacks.state_ring(&route.tenant, &route.provider_app, fs).await?;
        let capsule = callbacks
            .open_capsules(&route.tenant, service_key, service_sealer, env, fs)
            .await?;
        let (history, attempts) = self.config.open_exchange_histories(&route.parent).await?;
        let route_callback =
            PinnedAuthorizationMetadata::new(metadata.environment, [(route.provider_app, metadata.callback_uri)])
                .map_err(|_| ConnectorAuthoritiesError::InvalidOAuthCallbacks)?;
        let profiles = ConnectorCodeExchangeProfileSource::new(
            route.tenant.clone(),
            route.parent.clone(),
            history,
            inputs.client_authentication,
            inputs.authentication_context,
            route_callback,
        );
        let exchange = connector_native_code_exchange(
            route.tenant,
            route.parent,
            callbacks.services,
            attempts,
            profiles,
            SystemClock,
            capsule.code_opener,
            capsule.verifier_opener,
            state_ring,
            inputs.effects,
            inputs.stage,
            capsule.broker,
            capsule.broker_recipient,
        );
        Ok(NativeConnectorExchange {
            capsule_admission: capsule.admission,
            capsule_cipher: capsule.cipher,
            exchange,
        })
    }
}
