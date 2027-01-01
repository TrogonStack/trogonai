use std::future::Future;

use trogon_credential_domain::AuditCorrelationId;
use trogon_secret_store::{SecretMaterial, SecretStoreCorrelatedGet, SecretStoreError};
use trogon_std::SecretString;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ClientAuthenticationMethod, ProviderAppRef,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, credential_subject,
};
use zeroize::Zeroizing;

use crate::broker::ports::{KeyPolicy, KeyPolicyDecision, KeyPolicyRequest};
use crate::broker_material::{
    ClientAuthenticationRequest, ClientAuthenticationSource, RefreshAppFacts, RefreshAppSource, RefreshProfileError,
};
use crate::provider_grants::{ClientAuthentication, TokenEndpoint};

use super::credentials::{
    ExpectedClient, ProviderAppCredential, ProviderAppCredentialSource, ProviderAppStoreBinding,
    ProviderAppStoreBindingRequest, ProviderAppStoreBindingSource, credential_parent, machine_client,
    matches_client_authentication, valid_secret_ref,
};

/// The fixed, non-arbitrary input a custody signer may use for private-key
/// client authentication. A signer must construct the RFC 7523 assertion with
/// `iss = sub = client_id`, the token endpoint as audience, a short expiry and
/// a unique id. It never receives a caller-selected payload or private key.
#[derive(Clone, Debug)]
pub struct ClientAssertionSigningRequest {
    pub app_ref: ProviderAppRef,
    pub client_id: String,
    pub private_key_ref: SecretRef,
    pub private_key_version: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef,
    pub token_endpoint: TokenEndpoint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientAssertionSigningError {
    Denied,
    Unavailable,
    Invalid,
}

/// Signs only the fixed ProviderApp client-assertion shape through custody.
pub trait PrivateKeyJwtSigner: Send + Sync {
    fn sign_assertion(
        &self,
        request: &ClientAssertionSigningRequest,
    ) -> impl Future<Output = Result<SecretString, ClientAssertionSigningError>> + Send;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailablePrivateKeyJwtSigner;

impl PrivateKeyJwtSigner for UnavailablePrivateKeyJwtSigner {
    async fn sign_assertion(
        &self,
        _request: &ClientAssertionSigningRequest,
    ) -> Result<SecretString, ClientAssertionSigningError> {
        Err(ClientAssertionSigningError::Unavailable)
    }
}

/// Resolves ProviderApp client authentication from authoritative app and
/// credential state. Secret material is read only after every ownership and
/// policy check, and is revalidated after every material-related await.
pub struct ProviderAppClientAuthentication<A, C, B, S, K, J = UnavailablePrivateKeyJwtSigner> {
    apps: A,
    credentials: C,
    bindings: B,
    store: S,
    key_policy: K,
    signer: J,
}

impl<A, C, B, S, K> ProviderAppClientAuthentication<A, C, B, S, K, UnavailablePrivateKeyJwtSigner> {
    pub fn new(apps: A, credentials: C, bindings: B, store: S, key_policy: K) -> Self {
        Self {
            apps,
            credentials,
            bindings,
            store,
            key_policy,
            signer: UnavailablePrivateKeyJwtSigner,
        }
    }
}

impl<A, C, B, S, K, J> ProviderAppClientAuthentication<A, C, B, S, K, J> {
    pub fn with_private_key_signer(apps: A, credentials: C, bindings: B, store: S, key_policy: K, signer: J) -> Self {
        Self {
            apps,
            credentials,
            bindings,
            store,
            key_policy,
            signer,
        }
    }
}

impl<A, C, B, S, K, J> ClientAuthenticationSource for ProviderAppClientAuthentication<A, C, B, S, K, J>
where
    A: RefreshAppSource,
    C: ProviderAppCredentialSource,
    B: ProviderAppStoreBindingSource,
    S: SecretStoreCorrelatedGet<Error = SecretStoreError>,
    K: KeyPolicy,
    J: PrivateKeyJwtSigner,
{
    async fn authenticate(
        &self,
        request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        validate_request_shape(request)?;
        let expected = self.expected_client(request).await?;
        validate_request_client(request, &expected)?;

        let Some((_, credential_kind)) = &expected.credential else {
            if request.method != ClientAuthenticationMethod::None {
                return Err(RefreshProfileError::Denied);
            }
            return Ok(ClientAuthentication::None {
                client_id: Some(expected.client_id),
            });
        };
        if credential_kind != &request.credential_kind {
            return Err(RefreshProfileError::Denied);
        }

        let (credential, binding) = self.credential_and_binding(request, &expected).await?;
        let key_request = credential_key_request(request, &credential)?;
        recheck_key(&self.key_policy, &key_request).await?;

        let authentication = match request.method {
            ClientAuthenticationMethod::ClientSecretBasic | ClientAuthenticationMethod::ClientSecretPost => {
                self.client_secret(request, &binding, &key_request).await?
            }
            ClientAuthenticationMethod::PrivateKeyJwt => self.private_key_jwt(request, &expected, &credential).await?,
            ClientAuthenticationMethod::None | ClientAuthenticationMethod::Unspecified => {
                return Err(RefreshProfileError::Denied);
            }
        };

        self.revalidate(request, &expected, &credential, &key_request).await?;
        if !matches_client_authentication(&authentication, &expected.client_id, expected.method) {
            return Err(RefreshProfileError::Invalid);
        }
        Ok(authentication)
    }
}

impl<A, C, B, S, K, J> ProviderAppClientAuthentication<A, C, B, S, K, J>
where
    A: RefreshAppSource,
    C: ProviderAppCredentialSource,
    B: ProviderAppStoreBindingSource,
    S: SecretStoreCorrelatedGet<Error = SecretStoreError>,
    K: KeyPolicy,
    J: PrivateKeyJwtSigner,
{
    async fn expected_client(
        &self,
        request: &ClientAuthenticationRequest,
    ) -> Result<ExpectedClient, RefreshProfileError> {
        let app = self.apps.app(&request.app_ref).await?;
        validate_app(&app, request)?;
        let expected = machine_client(&app)?;
        if expected.issuer != app.issuer.value {
            return Err(RefreshProfileError::Invalid);
        }
        Ok(expected)
    }

    async fn credential_and_binding(
        &self,
        request: &ClientAuthenticationRequest,
        expected: &ExpectedClient,
    ) -> Result<(ProviderAppCredential, ProviderAppStoreBinding), RefreshProfileError> {
        let expected_credential = expected.credential.as_ref().ok_or(RefreshProfileError::Denied)?;
        if expected_credential.0 != request.credential_ref
            || expected_credential.1 != request.credential_kind
            || !valid_secret_ref(&request.credential_ref)
        {
            return Err(RefreshProfileError::Denied);
        }
        let credential = self
            .credentials
            .load(&request.app_ref, &request.credential_ref)
            .await
            .map_err(|_| RefreshProfileError::Unavailable)?
            .ok_or(RefreshProfileError::Denied)?;
        validate_credential(request, &credential)?;

        let binding_request = ProviderAppStoreBindingRequest {
            app_ref: request.app_ref.clone(),
            credential_ref: request.credential_ref.clone(),
            credential_kind: request.credential_kind,
            current_version: credential.current_version.clone(),
        };
        let binding = self
            .bindings
            .bind(&binding_request)
            .await
            .map_err(|_| RefreshProfileError::Unavailable)?
            .ok_or(RefreshProfileError::Denied)?;
        validate_binding(request, &credential, &binding)?;
        Ok((credential, binding))
    }

    async fn client_secret(
        &self,
        request: &ClientAuthenticationRequest,
        binding: &ProviderAppStoreBinding,
        key_request: &KeyPolicyRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        let material = self
            .store
            .get_correlated(&binding.store_ref, &store_correlation(key_request)?)
            .await
            .map_err(map_store_error)?;
        let SecretMaterial::Plaintext(secret) = material else {
            return Err(RefreshProfileError::Denied);
        };
        let secret = Zeroizing::new(secret.as_str().to_owned());
        if secret.is_empty() {
            return Err(RefreshProfileError::Denied);
        }
        let client_secret = SecretString::new(secret.as_str()).map_err(|_| RefreshProfileError::Denied)?;
        match request.method {
            ClientAuthenticationMethod::ClientSecretBasic => Ok(ClientAuthentication::ClientSecretBasic {
                client_id: request.client_id.clone(),
                client_secret,
            }),
            ClientAuthenticationMethod::ClientSecretPost => Ok(ClientAuthentication::ClientSecretPost {
                client_id: request.client_id.clone(),
                client_secret,
            }),
            _ => Err(RefreshProfileError::Denied),
        }
    }

    async fn private_key_jwt(
        &self,
        request: &ClientAuthenticationRequest,
        expected: &ExpectedClient,
        credential: &ProviderAppCredential,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        if credential.kind != CredentialKind::PrivateKey {
            return Err(RefreshProfileError::Denied);
        }
        let assertion = self
            .signer
            .sign_assertion(&ClientAssertionSigningRequest {
                app_ref: request.app_ref.clone(),
                client_id: expected.client_id.clone(),
                private_key_ref: request.credential_ref.clone(),
                private_key_version: credential.current_version.clone(),
                token_endpoint: request.token_endpoint.clone(),
            })
            .await
            .map_err(map_signing_error)?;
        if !valid_assertion(&assertion) {
            return Err(RefreshProfileError::Invalid);
        }
        Ok(ClientAuthentication::PrivateKeyJwt {
            client_id: request.client_id.clone(),
            assertion,
        })
    }

    async fn revalidate(
        &self,
        request: &ClientAuthenticationRequest,
        expected: &ExpectedClient,
        credential: &ProviderAppCredential,
        key_request: &KeyPolicyRequest,
    ) -> Result<(), RefreshProfileError> {
        recheck_key(&self.key_policy, key_request).await?;

        let app = self.apps.app(&request.app_ref).await?;
        validate_app(&app, request)?;
        let current = machine_client(&app)?;
        if &current != expected || current.issuer != app.issuer.value {
            return Err(RefreshProfileError::Denied);
        }

        let current_credential = self
            .credentials
            .load(&request.app_ref, &request.credential_ref)
            .await
            .map_err(|_| RefreshProfileError::Unavailable)?
            .ok_or(RefreshProfileError::Denied)?;
        validate_credential(request, &current_credential)?;
        if &current_credential != credential {
            return Err(RefreshProfileError::Denied);
        }
        recheck_key(&self.key_policy, key_request).await
    }
}

fn validate_request_shape(request: &ClientAuthenticationRequest) -> Result<(), RefreshProfileError> {
    if request.client_id.is_empty()
        || request.issuer.is_empty()
        || request.method == ClientAuthenticationMethod::Unspecified
        || request.key_policy.tenant_id.value.is_empty()
        || request.key_policy.credential_operation_id.value.is_empty()
        || request.key_policy.correlation_id.value.is_empty()
    {
        return Err(RefreshProfileError::Denied);
    }
    Ok(())
}

fn validate_app(app: &RefreshAppFacts, request: &ClientAuthenticationRequest) -> Result<(), RefreshProfileError> {
    if app.app_ref != request.app_ref
        || app.stream_revision == 0
        || app.lifecycle != trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle::Active
        || app.issuer.value != request.issuer
    {
        return Err(RefreshProfileError::Denied);
    }
    Ok(())
}

fn validate_request_client(
    request: &ClientAuthenticationRequest,
    expected: &ExpectedClient,
) -> Result<(), RefreshProfileError> {
    if request.client_id != expected.client_id || request.method != expected.method || request.issuer != expected.issuer
    {
        return Err(RefreshProfileError::Denied);
    }
    match (&expected.credential, request.method) {
        (None, ClientAuthenticationMethod::None) => Ok(()),
        (Some((credential_ref, credential_kind)), method)
            if method != ClientAuthenticationMethod::None
                && credential_ref == &request.credential_ref
                && credential_kind == &request.credential_kind =>
        {
            Ok(())
        }
        _ => Err(RefreshProfileError::Denied),
    }
}

fn validate_credential(
    request: &ClientAuthenticationRequest,
    credential: &ProviderAppCredential,
) -> Result<(), RefreshProfileError> {
    let subject_app = match credential.subject.subject.as_ref() {
        Some(credential_subject::Subject::ProviderApp(app)) => app.as_ref(),
        _ => return Err(RefreshProfileError::Denied),
    };
    let expected_parent = credential_parent(&request.app_ref).ok_or(RefreshProfileError::Denied)?;
    if credential.secret_ref != request.credential_ref
        || credential.kind != request.credential_kind
        || credential.purpose != CredentialPurpose::Live
        || credential.lifecycle != CredentialLifecycle::Active
        || credential.unsettled_refresh
        || credential.current_version.secret.as_option() != Some(&request.credential_ref)
        || credential.current_version.version == 0
        || subject_app != &request.app_ref
        || credential.resource_parent != expected_parent
    {
        return Err(RefreshProfileError::Denied);
    }
    Ok(())
}

fn validate_binding(
    request: &ClientAuthenticationRequest,
    credential: &ProviderAppCredential,
    binding: &ProviderAppStoreBinding,
) -> Result<(), RefreshProfileError> {
    if binding.secret_ref != request.credential_ref
        || binding.store_ref.version().get() != credential.current_version.version
        || binding.store_ref.version().get() == 0
    {
        return Err(RefreshProfileError::Denied);
    }
    Ok(())
}

fn credential_key_request(
    request: &ClientAuthenticationRequest,
    credential: &ProviderAppCredential,
) -> Result<KeyPolicyRequest, RefreshProfileError> {
    let mut key_request = request.key_policy.clone();
    key_request.credential_generation = credential.current_version.version;
    if key_request.credential_generation == 0 {
        return Err(RefreshProfileError::Denied);
    }
    Ok(key_request)
}

async fn recheck_key<K: KeyPolicy>(key_policy: &K, request: &KeyPolicyRequest) -> Result<(), RefreshProfileError> {
    match key_policy.recheck(request.clone()).await {
        Ok(KeyPolicyDecision::Eligible) => Ok(()),
        Ok(KeyPolicyDecision::Denied) => Err(RefreshProfileError::Denied),
        Err(_) => Err(RefreshProfileError::Unavailable),
    }
}

fn map_store_error(error: SecretStoreError) -> RefreshProfileError {
    match error {
        SecretStoreError::Missing { .. }
        | SecretStoreError::Unreadable { .. }
        | SecretStoreError::StaticVersionMismatch
        | SecretStoreError::StaticVersionRetired => RefreshProfileError::Denied,
        SecretStoreError::BackendUnavailable { .. } => RefreshProfileError::Unavailable,
        SecretStoreError::Unwritable { .. } | SecretStoreError::InvalidGenerated { .. } => RefreshProfileError::Invalid,
    }
}

fn store_correlation(request: &KeyPolicyRequest) -> Result<AuditCorrelationId, RefreshProfileError> {
    AuditCorrelationId::new(&request.correlation_id.value).map_err(|_| RefreshProfileError::Denied)
}

fn map_signing_error(error: ClientAssertionSigningError) -> RefreshProfileError {
    match error {
        ClientAssertionSigningError::Denied => RefreshProfileError::Denied,
        ClientAssertionSigningError::Unavailable => RefreshProfileError::Unavailable,
        ClientAssertionSigningError::Invalid => RefreshProfileError::Invalid,
    }
}

fn valid_assertion(assertion: &SecretString) -> bool {
    let value = assertion.as_str();
    value.len() <= 16 * 1024 && value.split('.').count() == 3 && value.split('.').all(|segment| !segment.is_empty())
}
