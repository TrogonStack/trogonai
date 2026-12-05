use std::error::Error;
use std::future::Future;

use trogonai_proto::connections::provider_apps::v1alpha1::{grant_client_app, provider_app_kind};
use trogonai_proto::connections::types::v1alpha1::{
    ClientAuthenticationMethod, CredentialResourceParent, Digest, ProviderAppRef,
};
use trogonai_proto::secrets::credentials::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject, credential_subject,
};
use trogonai_proto::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use crate::broker::custody_admission::CustodyCredentialHistory;
use crate::broker_credential_history::is_valid_resource_parent;
pub(crate) use crate::broker_credential_history::provider_app_credential_parent as credential_parent;
use crate::broker_material::RefreshAppFacts;
use crate::provider_grants::ClientAuthentication;

/// The authoritative, non-secret facts of the ProviderApp credential being
/// resolved. The subject and storage parent are retained so an app reference
/// cannot authorize a credential that belongs to another app.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAppCredential {
    pub secret_ref: SecretRef,
    pub kind: CredentialKind,
    pub purpose: CredentialPurpose,
    pub lifecycle: CredentialLifecycle,
    pub current_version: SecretVersionRef,
    pub subject: CredentialSubject,
    pub resource_parent: CredentialResourceParent,
    pub unsettled_refresh: bool,
}

/// Reads the authoritative `secrets/credentials` state for one app-owned
/// credential. The implementation must scope the read to the app's custody
/// namespace; an unknown credential is `Ok(None)`.
pub trait ProviderAppCredentialSource: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn load(
        &self,
        app_ref: &ProviderAppRef,
        credential_ref: &SecretRef,
    ) -> impl Future<Output = Result<Option<ProviderAppCredential>, Self::Error>> + Send;
}

/// Reads ProviderApp credentials in the exact project or platform namespace
/// of the app, using the protected custody history backend.
pub struct AuthoritativeProviderAppCredentials<H> {
    history: H,
}

impl<H> AuthoritativeProviderAppCredentials<H> {
    pub fn new(history: H) -> Self {
        Self { history }
    }
}

impl<H> ProviderAppCredentialSource for AuthoritativeProviderAppCredentials<H>
where
    H: CustodyCredentialHistory,
{
    type Error = H::Error;

    async fn load(
        &self,
        app_ref: &ProviderAppRef,
        credential_ref: &SecretRef,
    ) -> Result<Option<ProviderAppCredential>, Self::Error> {
        let Some(parent) = credential_parent(app_ref).filter(is_valid_resource_parent) else {
            return Ok(None);
        };
        if app_ref.provider_app_id.as_option().is_none_or(|id| id.value.is_empty()) || !valid_secret_ref(credential_ref)
        {
            return Ok(None);
        }
        let Some(credential) = self.history.load(&parent, credential_ref).await? else {
            return Ok(None);
        };
        let subject = credential
            .subject
            .as_option()
            .and_then(|subject| subject.subject.as_ref());
        if credential.secret_ref.as_option() != Some(credential_ref)
            || credential.resource_parent.as_option() != Some(&parent)
            || !matches!(subject, Some(credential_subject::Subject::ProviderApp(owner)) if owner.as_ref() == app_ref)
        {
            return Ok(None);
        }
        Ok(Some(ProviderAppCredential {
            secret_ref: credential.secret_ref.as_option().cloned().unwrap_or_default(),
            kind: credential.kind.as_known().unwrap_or_default(),
            purpose: credential.purpose.as_known().unwrap_or_default(),
            lifecycle: credential.lifecycle.as_known().unwrap_or_default(),
            current_version: credential.current_version.as_option().cloned().unwrap_or_default(),
            subject: credential.subject.as_option().cloned().unwrap_or_default(),
            resource_parent: credential.resource_parent.as_option().cloned().unwrap_or_default(),
            unsettled_refresh: credential.unsettled_refresh.is_set(),
        }))
    }
}

/// The service-selected, immutable binding from an app-owned `SecretRef` to
/// the secret store's own versioned `CredentialRef`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAppStoreBindingRequest {
    pub app_ref: ProviderAppRef,
    pub credential_ref: SecretRef,
    pub credential_kind: CredentialKind,
    pub current_version: SecretVersionRef,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAppStoreBinding {
    pub secret_ref: SecretRef,
    pub store_ref: trogon_credential_domain::CredentialRef,
}

/// Resolves the store binding for exactly the authoritative credential. The
/// implementation must not accept a caller-selected store path or version.
pub trait ProviderAppStoreBindingSource: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn bind(
        &self,
        request: &ProviderAppStoreBindingRequest,
    ) -> impl Future<Output = Result<Option<ProviderAppStoreBinding>, Self::Error>> + Send;
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExpectedClient {
    pub(crate) client_id: String,
    pub(crate) issuer: String,
    pub(crate) method: ClientAuthenticationMethod,
    pub(crate) credential: Option<(SecretRef, CredentialKind)>,
    pub(crate) discovery_digest: Option<Digest>,
}

pub(crate) fn browser_client(
    app: &RefreshAppFacts,
) -> Result<ExpectedClient, crate::broker_material::RefreshProfileError> {
    expected_client(app, false)
}

pub(crate) fn machine_client(
    app: &RefreshAppFacts,
) -> Result<ExpectedClient, crate::broker_material::RefreshProfileError> {
    expected_client(app, true)
}

fn expected_client(
    app: &RefreshAppFacts,
    allow_grant_client: bool,
) -> Result<ExpectedClient, crate::broker_material::RefreshProfileError> {
    use crate::broker_material::RefreshProfileError;

    let kind = app.kind.as_ref().ok_or(RefreshProfileError::Invalid)?;
    let (client_id, issuer, method, credential, discovery_digest) = match kind.kind.as_ref() {
        Some(provider_app_kind::Kind::OauthClient(client)) => {
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(RefreshProfileError::Invalid)?;
            (
                client.client_id.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                client_credential(method, client.client_secret.as_option(), client.signing_key.as_option())?,
                client.discovery_snapshot_digest.as_option().cloned(),
            )
        }
        Some(provider_app_kind::Kind::ClientIdMetadataDocument(client)) => {
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(RefreshProfileError::Invalid)?;
            let credential = match method {
                ClientAuthenticationMethod::None => {
                    if client.signing_key.as_option().is_some() {
                        return Err(RefreshProfileError::Invalid);
                    }
                    None
                }
                ClientAuthenticationMethod::PrivateKeyJwt => Some((
                    client
                        .signing_key
                        .as_option()
                        .cloned()
                        .ok_or(RefreshProfileError::Invalid)?,
                    CredentialKind::PrivateKey,
                )),
                _ => return Err(RefreshProfileError::Invalid),
            };
            (
                client.document_url.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                credential,
                client.discovery_snapshot_digest.as_option().cloned(),
            )
        }
        Some(provider_app_kind::Kind::DynamicClient(client)) => {
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(RefreshProfileError::Invalid)?;
            (
                client.client_id.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                client_credential(method, client.client_secret.as_option(), client.signing_key.as_option())?,
                client.discovery_snapshot_digest.as_option().cloned(),
            )
        }
        Some(provider_app_kind::Kind::GrantClient(client)) if allow_grant_client => {
            let (method, credential) = match client.client_authentication.as_ref() {
                Some(grant_client_app::ClientAuthentication::ClientSecretBasic(secret)) => (
                    ClientAuthenticationMethod::ClientSecretBasic,
                    Some((secret.as_ref().clone(), CredentialKind::ClientSecret)),
                ),
                Some(grant_client_app::ClientAuthentication::ClientSecretPost(secret)) => (
                    ClientAuthenticationMethod::ClientSecretPost,
                    Some((secret.as_ref().clone(), CredentialKind::ClientSecret)),
                ),
                Some(grant_client_app::ClientAuthentication::SigningKey(key)) => (
                    ClientAuthenticationMethod::PrivateKeyJwt,
                    Some((key.as_ref().clone(), CredentialKind::PrivateKey)),
                ),
                None => return Err(RefreshProfileError::Invalid),
            };
            (
                client.client_id.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                credential,
                None,
            )
        }
        Some(provider_app_kind::Kind::GrantClient(_) | provider_app_kind::Kind::InstallationApp(_)) | None => {
            return Err(RefreshProfileError::Invalid);
        }
    };
    if client_id.is_empty() || issuer.value.is_empty() {
        return Err(RefreshProfileError::Invalid);
    }
    Ok(ExpectedClient {
        client_id,
        issuer: issuer.value,
        method,
        credential,
        discovery_digest,
    })
}

fn client_credential(
    method: ClientAuthenticationMethod,
    client_secret: Option<&SecretRef>,
    signing_key: Option<&SecretRef>,
) -> Result<Option<(SecretRef, CredentialKind)>, crate::broker_material::RefreshProfileError> {
    use crate::broker_material::RefreshProfileError;

    match method {
        ClientAuthenticationMethod::None => {
            if client_secret.is_some() || signing_key.is_some() {
                return Err(RefreshProfileError::Invalid);
            }
            Ok(None)
        }
        ClientAuthenticationMethod::ClientSecretBasic | ClientAuthenticationMethod::ClientSecretPost => {
            if signing_key.is_some() {
                return Err(RefreshProfileError::Invalid);
            }
            Ok(Some((
                client_secret.cloned().ok_or(RefreshProfileError::Invalid)?,
                CredentialKind::ClientSecret,
            )))
        }
        ClientAuthenticationMethod::PrivateKeyJwt => {
            if client_secret.is_some() {
                return Err(RefreshProfileError::Invalid);
            }
            Ok(Some((
                signing_key.cloned().ok_or(RefreshProfileError::Invalid)?,
                CredentialKind::PrivateKey,
            )))
        }
        ClientAuthenticationMethod::Unspecified => Err(RefreshProfileError::Invalid),
    }
}

pub(crate) fn matches_client_authentication(
    authentication: &ClientAuthentication,
    client_id: &str,
    method: ClientAuthenticationMethod,
) -> bool {
    match (method, authentication) {
        (
            ClientAuthenticationMethod::ClientSecretBasic,
            ClientAuthentication::ClientSecretBasic {
                client_id: actual,
                client_secret,
            },
        )
        | (
            ClientAuthenticationMethod::ClientSecretPost,
            ClientAuthentication::ClientSecretPost {
                client_id: actual,
                client_secret,
            },
        ) => actual == client_id && !client_secret.as_str().is_empty(),
        (
            ClientAuthenticationMethod::PrivateKeyJwt,
            ClientAuthentication::PrivateKeyJwt {
                client_id: actual,
                assertion,
            },
        ) => actual == client_id && !assertion.as_str().is_empty(),
        (ClientAuthenticationMethod::None, ClientAuthentication::None { client_id: actual }) => {
            actual.as_deref() == Some(client_id)
        }
        _ => false,
    }
}

pub(crate) fn valid_secret_ref(secret_ref: &SecretRef) -> bool {
    secret_ref.id.len() == 43
        && secret_ref
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}
