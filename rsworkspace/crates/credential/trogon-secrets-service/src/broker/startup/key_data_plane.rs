use std::sync::Arc;
use std::time::Duration;

use trogon_key_custody::data_plane::{FileJwtAssertion, JwtWorkloadCredential, OpenBaoDataPlaneAuth};
use trogon_key_custody::openbao_binding_validation::{OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport};
use trogon_key_management_openbao::{PublicEgress, SystemDnsResolver};
use trogon_std::ReadFile;

use crate::broker_material::{ClientAuthenticationSource, ValidityPolicy};
use crate::broker_token_envelope::CustodyTokenSetEnvelope;
use crate::provider_grants::{ProviderGrantEffects, ProviderHttp};

use super::{BrokerStartupError, NativeConnectorStartup, NativeStoredOAuthStartupInputs};

pub type ConfiguredKeyDataPlaneTransport = OpenBaoRegistrationTransport<SystemDnsResolver>;
pub type ConfiguredKeyDataPlaneTokens =
    OpenBaoRegistrationTokenSource<JwtWorkloadCredential<FileJwtAssertion>, ConfiguredKeyDataPlaneTransport>;

impl NativeConnectorStartup {
    /// Supplies the native stored-OAuth route with the configured workload identity.
    pub fn configured_stored_oauth_inputs<A, H>(
        &self,
        fs: Arc<dyn ReadFile + Send + Sync>,
        client_authentication: A,
        effects: ProviderGrantEffects<H>,
        validity: ValidityPolicy,
    ) -> Result<
        NativeStoredOAuthStartupInputs<ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens, A, H>,
        BrokerStartupError,
    >
    where
        A: ClientAuthenticationSource,
        H: ProviderHttp,
    {
        let (key_transport, key_tokens, key_timeout) = self.configured_data_plane(fs)?;
        Ok(NativeStoredOAuthStartupInputs {
            key_transport,
            key_tokens,
            key_timeout,
            client_authentication,
            effects,
            validity,
        })
    }

    /// Opens an envelope backed by the configured read-only Key Custody authority.
    pub async fn open_configured_token_set_envelope(
        &self,
        fs: Arc<dyn ReadFile + Send + Sync>,
    ) -> Result<
        CustodyTokenSetEnvelope<ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens>,
        BrokerStartupError,
    > {
        let (transport, tokens, timeout) = self.configured_data_plane(fs)?;
        Box::pin(self.open_token_set_envelope(transport, tokens, timeout)).await
    }

    pub(super) fn configured_data_plane(
        &self,
        fs: Arc<dyn ReadFile + Send + Sync>,
    ) -> Result<(ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens, Duration), BrokerStartupError> {
        let settings = self
            .config
            .key_custody_data_plane()
            .ok_or(BrokerStartupError::MissingKeyCustodyDataPlane)?;
        let timeout = Duration::from_millis(settings.timeout_ms.get());
        let jwt = FileJwtAssertion::new(&settings.workload_jwt_file, fs)?;
        let (transport, tokens) =
            OpenBaoDataPlaneAuth::from_jwt_with_egress(jwt, SystemDnsResolver, PublicEgress, timeout).into_parts();
        Ok((transport, tokens, timeout))
    }
}
