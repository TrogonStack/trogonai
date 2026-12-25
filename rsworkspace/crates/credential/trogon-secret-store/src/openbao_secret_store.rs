use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use trogon_credential_domain::{
    AuditCorrelationId, CredentialIdentity, CredentialKey, CredentialMetadata, CredentialPath, CredentialRef,
    CredentialStatus, CredentialVersion,
};
use trogon_std::{SecretString, SystemClock};
use url::Url;

use super::constants::{CAS_MISMATCH, RELEASE_REQUEST_TIMEOUT, STATIC_TOKEN_REQUEST_TIMEOUT, TOKEN_CREATE_PATH};
use super::openbao_app_role_session::OpenBaoClock;
use super::openbao_child_tokens::OpenBaoChildTokenRequest;
use super::openbao_http::{api_url, send_empty, send_json};
use super::{
    OpenBaoAppRole, OpenBaoAppRoleSession, OpenBaoAuthResponse, OpenBaoCallError, OpenBaoCaller, OpenBaoChildTokens,
    OpenBaoLoginError, OpenBaoSecretStoreConfigError, OpenBaoTokenSource, SecretDestroyReason, SecretMaterial,
    SecretStoreCasError, SecretStoreCompareAndSet, SecretStoreCreateError, SecretStoreCreateTokenSet,
    SecretStoreDestroy, SecretStoreError, SecretStoreGet, SecretStoreMetadata, SecretStorePut, SecretStoreRevoke,
    SecretStoreRotate, SecretStoreTokenSetCompareAndSet, SecretStoreTokenSetDestroy, SecretStoreTokenSetGet,
    StaticSecretRead, StaticSecretStore, TokenSetCreateError, TokenSetCreatePolicy, TokenSetLocator, TokenSetRef,
    TokenSetStoreError, fingerprint,
};

#[derive(Clone)]
pub struct OpenBaoSecretStore {
    address: Url,
    tokens: OpenBaoTokenSource,
    mount: OpenBaoMount,
    http: reqwest::Client,
}

impl OpenBaoSecretStore {
    pub fn new(
        address: impl AsRef<str>,
        token: impl AsRef<str>,
        transport: OpenBaoTransport,
    ) -> Result<Self, OpenBaoSecretStoreConfigError> {
        Self::new_with_ca(address, token, transport, None)
    }

    pub fn new_with_ca(
        address: impl AsRef<str>,
        token: impl AsRef<str>,
        transport: OpenBaoTransport,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OpenBaoSecretStoreConfigError> {
        Self::with_mount_and_ca(address, token, transport, OpenBaoMount::default(), ca_pem)
    }

    pub fn with_mount(
        address: impl AsRef<str>,
        token: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
    ) -> Result<Self, OpenBaoSecretStoreConfigError> {
        Self::with_mount_and_ca(address, token, transport, mount, None)
    }

    pub fn with_mount_and_ca(
        address: impl AsRef<str>,
        token: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OpenBaoSecretStoreConfigError> {
        let address = parse_address(address, transport)?;
        let token = SecretString::new(token).map_err(OpenBaoSecretStoreConfigError::EmptyToken)?;
        Ok(Self {
            address,
            tokens: OpenBaoTokenSource::Static(token),
            mount,
            http: http_client(STATIC_TOKEN_REQUEST_TIMEOUT, ca_pem)?,
        })
    }

    /// Logs in with `approle` before returning, so a store that cannot
    /// authenticate is never built. The returned store performs custody
    /// writes, including the token-set compare-and-set; release reads use
    /// [`OpenBaoReleaseReader`](super::OpenBaoReleaseReader), which mints a
    /// child token per read.
    pub async fn login(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_ca(address, transport, mount, approle, None).await
    }

    pub async fn login_with_ca(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_clock_and_ca(address, transport, mount, approle, ca_pem, Arc::new(SystemClock)).await
    }

    pub(crate) async fn login_with_clock_and_ca(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        ca_pem: Option<&[u8]>,
        clock: OpenBaoClock,
    ) -> Result<Self, OpenBaoLoginError> {
        let address = parse_address(address, transport)?;
        let http = http_client(RELEASE_REQUEST_TIMEOUT, ca_pem)?;
        let session = OpenBaoAppRoleSession::start(approle, clock, &http, &address)
            .await
            .map_err(OpenBaoLoginError::failed)?;
        Ok(Self {
            address,
            tokens: OpenBaoTokenSource::AppRole(Arc::new(session)),
            mount,
            http,
        })
    }

    pub fn data_path(&self, key: &CredentialKey) -> String {
        format!("{}/data/{}", self.mount, credential_path(key))
    }

    pub fn metadata_path(&self, key: &CredentialKey) -> String {
        format!("{}/metadata/{}", self.mount, credential_path(key))
    }

    /// Where one ADR 0095 token-set envelope's data lives.
    pub fn token_set_data_path(&self, locator: &TokenSetLocator) -> String {
        format!(
            "{}/data/{}",
            self.mount,
            OpenBaoSecretPath::TokenSet(locator.clone()).encoded()
        )
    }

    /// Where one ADR 0095 token-set envelope's metadata lives.
    pub fn token_set_metadata_path(&self, locator: &TokenSetLocator) -> String {
        format!(
            "{}/metadata/{}",
            self.mount,
            OpenBaoSecretPath::TokenSet(locator.clone()).encoded()
        )
    }

    /// The token this store holds, renewed or replaced first when it is close
    /// to expiry.
    pub(crate) async fn token(&self) -> Result<SecretString, SecretStoreError> {
        self.tokens.token(&self.http, &self.address).await
    }

    /// A short-lived view of this store that sends `child` as its only token.
    ///
    /// The child is minted for one operation by [`Self::mint_child_token`].
    /// Callers keep the returned store only for that operation; the adapter
    /// does not retain it or its plaintext result.
    pub(crate) fn for_child_token(&self, child: SecretString) -> Self {
        Self {
            tokens: OpenBaoTokenSource::Static(child),
            ..self.clone()
        }
    }

    /// Mints one use-bounded child through the configured token role.
    pub(crate) async fn mint_child_token(
        &self,
        child_tokens: &OpenBaoChildTokens,
        correlation_id: &AuditCorrelationId,
        num_uses: u32,
        display_name: &'static str,
    ) -> Result<SecretString, SecretStoreError> {
        let login = OpenBaoCaller::correlated(self.token().await?, correlation_id.clone());
        let url = api_url(&self.address, &format!("{TOKEN_CREATE_PATH}/{}", child_tokens.role()))
            .map_err(OpenBaoCallError::InvalidEndpoint)
            .map_err(OpenBaoCallError::into_store_error)?;
        let response: OpenBaoAuthResponse = send_json(login.authorize(self.http.post(url)).json(
            &OpenBaoChildTokenRequest::new(child_tokens, correlation_id, num_uses, display_name),
        ))
        .await
        .map_err(OpenBaoCallError::into_store_error)?;
        Ok(response.into_token())
    }

    async fn caller(&self) -> Result<OpenBaoCaller, SecretStoreError> {
        Ok(OpenBaoCaller::new(self.token().await?))
    }

    fn endpoint(&self, kind: OpenBaoEndpoint, key: &CredentialKey) -> Result<Url, SecretStoreError> {
        self.endpoint_for(kind, &OpenBaoSecretPath::Credential(key.clone()))
            .map_err(OpenBaoCallError::into_store_error)
    }

    fn endpoint_for(&self, kind: OpenBaoEndpoint, path: &OpenBaoSecretPath) -> Result<Url, OpenBaoCallError> {
        api_url(
            &self.address,
            &format!("/v1/{}/{}/{}", self.mount, kind.as_str(), path.encoded()),
        )
        .map_err(OpenBaoCallError::InvalidEndpoint)
    }

    fn backend_error(&self, message: String) -> SecretStoreError {
        SecretStoreError::BackendUnavailable { message }
    }
}

/// Whether a refused write is OpenBao refusing a stale check-and-set. It has
/// no error code for that, only this entry in its `errors` list.
fn is_cas_mismatch(body: &str) -> bool {
    #[derive(Deserialize)]
    struct Refusal {
        errors: Vec<String>,
    }
    serde_json::from_str::<Refusal>(body).is_ok_and(|refusal| refusal.errors.iter().any(|error| error == CAS_MISMATCH))
}

fn parse_address(address: impl AsRef<str>, transport: OpenBaoTransport) -> Result<Url, OpenBaoSecretStoreConfigError> {
    let mut address = Url::parse(address.as_ref()).map_err(OpenBaoSecretStoreConfigError::InvalidAddress)?;
    // Every API path is joined onto the address, which drops its query and
    // fragment, so an address carrying either would not be the one called.
    if address.query().is_some() || address.fragment().is_some() {
        return Err(OpenBaoSecretStoreConfigError::AddressQueryOrFragment);
    }
    // A trailing slash keeps a path prefix (OpenBao behind a reverse proxy)
    // when an API path is joined onto the address.
    if !address.path().ends_with('/') {
        let path = format!("{}/", address.path());
        address.set_path(&path);
    }
    transport.admit(&address)?;
    Ok(address)
}

fn http_client(timeout: Duration, ca_pem: Option<&[u8]>) -> Result<reqwest::Client, OpenBaoSecretStoreConfigError> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(ca_pem) = ca_pem {
        let certificates = ca_certificates(ca_pem)?;
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    builder.build().map_err(OpenBaoSecretStoreConfigError::HttpClient)
}

fn ca_certificates(pem: &[u8]) -> Result<Vec<reqwest::Certificate>, OpenBaoSecretStoreConfigError> {
    use super::openbao_secret_store_config_error::MAX_OPENBAO_CA_BUNDLE_BYTES;

    if pem.len() > MAX_OPENBAO_CA_BUNDLE_BYTES {
        return Err(OpenBaoSecretStoreConfigError::CaBundleTooLarge);
    }
    let certificates =
        reqwest::Certificate::from_pem_bundle(pem).map_err(OpenBaoSecretStoreConfigError::InvalidCaBundle)?;
    if certificates.is_empty() {
        return Err(OpenBaoSecretStoreConfigError::EmptyCaBundle);
    }
    Ok(certificates)
}

impl fmt::Debug for OpenBaoSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBaoSecretStore")
            .field("address", &self.address)
            .field("mount", &self.mount)
            .field("token", &"***")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenBaoMount(Arc<str>);

impl OpenBaoMount {
    pub fn new(value: impl AsRef<str>) -> Result<Self, OpenBaoMountError> {
        let value = value.as_ref();
        if value.is_empty() {
            return Err(OpenBaoMountError::Empty);
        }
        for ch in value.chars() {
            if !is_mount_char(ch) {
                return Err(OpenBaoMountError::InvalidCharacter(ch));
            }
        }
        if matches!(value, "." | "..") {
            return Err(OpenBaoMountError::DotSegment);
        }
        Ok(Self(Arc::from(value)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for OpenBaoMount {
    fn default() -> Self {
        Self(Arc::from("secret"))
    }
}

impl fmt::Display for OpenBaoMount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OpenBaoMountError {
    #[error("OpenBao mount must not be empty")]
    Empty,
    #[error("OpenBao mount contains invalid character '{0}'")]
    InvalidCharacter(char),
    #[error("OpenBao mount must not be a dot path segment")]
    DotSegment,
}

fn is_mount_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenBaoTransport {
    TlsRequired,
    PlaintextAllowed,
}

impl OpenBaoTransport {
    fn admit(self, address: &Url) -> Result<(), OpenBaoSecretStoreConfigError> {
        match (self, address.scheme()) {
            (Self::TlsRequired, "http") => Err(OpenBaoSecretStoreConfigError::PlaintextAddress),
            _ => Ok(()),
        }
    }
}

impl StaticSecretStore for OpenBaoSecretStore {
    async fn create_static(
        &self,
        key: &CredentialKey,
        value: SecretString,
        correlation_id: &AuditCorrelationId,
    ) -> Result<CredentialVersion, SecretStoreCreateError> {
        let token = self.token().await.map_err(|_| SecretStoreCreateError::Unavailable)?;
        let caller = OpenBaoCaller::correlated(token, correlation_id.clone());
        let endpoint = self
            .endpoint_for(OpenBaoEndpoint::Data, &OpenBaoSecretPath::Static(key.clone()))
            .map_err(|_| SecretStoreCreateError::Unavailable)?;
        let request = OpenBaoConditionalWrite {
            options: OpenBaoWriteOptions { cas: 0 },
            data: OpenBaoWriteRequestData { value: value.as_str() },
        };
        match send_json::<OpenBaoWriteResponse>(caller.authorize(self.http.post(endpoint)).json(&request)).await {
            Ok(response) if response.data.version == 1 => Ok(CredentialVersion::initial()),
            Err(OpenBaoCallError::Status {
                status: StatusCode::BAD_REQUEST,
                body,
            }) if is_cas_mismatch(&body) => Err(SecretStoreCreateError::AlreadyExists),
            _ => Err(SecretStoreCreateError::Unavailable),
        }
    }

    async fn static_version(&self, key: &CredentialKey) -> Result<CredentialVersion, SecretStoreError> {
        self.active_static_version(key, &self.caller().await?).await
    }
}

impl OpenBaoSecretStore {
    async fn active_static_version(
        &self,
        key: &CredentialKey,
        caller: &OpenBaoCaller,
    ) -> Result<CredentialVersion, SecretStoreError> {
        let metadata = self
            .openbao_metadata_at(&OpenBaoSecretPath::Static(key.clone()), caller)
            .await
            .map_err(|_| SecretStoreError::static_unavailable())?
            .ok_or_else(SecretStoreError::static_unavailable)?;
        let version = CredentialVersion::new(metadata.data.current_version)
            .map_err(|_| SecretStoreError::static_unavailable())?;
        match metadata.data.status(version, Utc::now()) {
            Some(CredentialStatus::Active) => Ok(version),
            Some(CredentialStatus::Revoked | CredentialStatus::Destroyed) => {
                Err(SecretStoreError::StaticVersionRetired)
            }
            _ => Err(SecretStoreError::static_unavailable()),
        }
    }
}

impl StaticSecretRead for OpenBaoSecretStore {
    async fn get_static(
        &self,
        key: &CredentialKey,
        version: CredentialVersion,
        correlation: &AuditCorrelationId,
    ) -> Result<SecretString, SecretStoreError> {
        let caller = OpenBaoCaller::correlated(self.token().await?, correlation.clone());
        if self.active_static_version(key, &caller).await? != version {
            return Err(SecretStoreError::StaticVersionMismatch);
        }
        // Read latest, without a historical version selector. A rotation after
        // the metadata check must be observed and refused with the data.
        let url = self
            .endpoint_for(OpenBaoEndpoint::Data, &OpenBaoSecretPath::Static(key.clone()))
            .map_err(|_| SecretStoreError::static_unavailable())?;
        let response: OpenBaoStaticReadResponse = send_json(caller.authorize(self.http.get(url)))
            .await
            .map_err(|_| SecretStoreError::static_unavailable())?;
        let metadata = response.data.metadata;
        let observed = CredentialVersion::new(metadata.version).map_err(|_| SecretStoreError::static_unavailable())?;
        if observed != version {
            return Err(SecretStoreError::StaticVersionMismatch);
        }
        if metadata.destroyed || metadata.deletion_time.is_some_and(|time| time <= Utc::now()) {
            return Err(SecretStoreError::StaticVersionRetired);
        }
        SecretString::new(response.data.data.value).map_err(|_| SecretStoreError::static_unavailable())
    }
}

impl SecretStorePut for OpenBaoSecretStore {
    type Error = SecretStoreError;

    async fn put(&self, identity: CredentialIdentity, value: SecretString) -> Result<CredentialRef, Self::Error> {
        let caller = self.caller().await?;
        let response: OpenBaoWriteResponse = send_json(
            caller
                .authorize(self.http.post(self.endpoint(OpenBaoEndpoint::Data, &identity.key())?))
                .json(&OpenBaoWriteRequest::new(&value)),
        )
        .await
        .map_err(OpenBaoCallError::into_store_error)?;
        let credential = CredentialRef::new(identity, response.data.version()?);
        self.describe_stored(&credential, &caller).await;
        Ok(credential)
    }
}

impl SecretStoreGet for OpenBaoSecretStore {
    type Error = SecretStoreError;

    async fn get(&self, credential: &CredentialRef) -> Result<SecretMaterial, Self::Error> {
        self.read_material(credential, &self.caller().await?).await
    }
}

impl SecretStoreRotate for OpenBaoSecretStore {
    type Error = SecretStoreError;

    async fn rotate(&self, credential: &CredentialRef, value: SecretString) -> Result<CredentialRef, Self::Error> {
        let caller = self.caller().await?;
        let metadata = self.metadata_as(credential, &caller).await?;
        let status = metadata.status();
        if !status.is_writable() {
            return Err(SecretStoreError::Unwritable {
                credential: credential.clone(),
                status,
            });
        }

        // Only the current version is writable, so check-and-set on it: of
        // concurrent rotations of the same version, OpenBao admits the first
        // and refuses the rest, whose version is then no longer current.
        let response: OpenBaoWriteResponse = match send_json(
            caller
                .authorize(self.http.post(self.endpoint(OpenBaoEndpoint::Data, &credential.key())?))
                .json(&OpenBaoWriteRequest::new(&value).check_and_set(credential.version())),
        )
        .await
        {
            Ok(response) => response,
            Err(OpenBaoCallError::Status {
                status: StatusCode::BAD_REQUEST,
                body,
            }) if is_cas_mismatch(&body) => {
                return Err(SecretStoreError::Unwritable {
                    credential: credential.clone(),
                    status: CredentialStatus::Previous,
                });
            }
            Err(error) => return Err(error.into_store_error()),
        };

        let rotated = credential.with_version(response.data.version()?);
        self.describe_stored(&rotated, &caller).await;
        Ok(rotated)
    }
}

impl SecretStoreCompareAndSet for OpenBaoSecretStore {
    async fn compare_and_set(
        &self,
        expected: &CredentialRef,
        value: SecretString,
        correlation_id: &AuditCorrelationId,
    ) -> Result<CredentialRef, SecretStoreCasError> {
        let token = self.token().await.map_err(|_| SecretStoreCasError::Unavailable)?;
        let caller = OpenBaoCaller::correlated(token, correlation_id.clone());
        let path = OpenBaoSecretPath::Credential(expected.key());
        let version = self
            .compare_and_set_at(&path, expected.version(), &value, &caller)
            .await?;
        let written = expected.with_version(version);
        self.describe_stored(&written, &caller).await;
        Ok(written)
    }
}

impl SecretStoreCreateTokenSet for OpenBaoSecretStore {
    async fn create_token_set(
        &self,
        locator: &TokenSetLocator,
        value: SecretString,
        policy: TokenSetCreatePolicy,
        correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetRef, TokenSetCreateError> {
        let required = locator.create_policy();
        if policy != required {
            return Err(TokenSetCreateError::StoragePolicy { policy: required });
        }
        let token = self.token().await.map_err(|_| TokenSetCreateError::Unavailable)?;
        let caller = OpenBaoCaller::correlated(token, correlation_id.clone());
        let path = OpenBaoSecretPath::TokenSet(locator.clone());

        match self
            .openbao_metadata_at(&path, &caller)
            .await
            .map_err(|_| TokenSetCreateError::Unavailable)?
        {
            Some(metadata) => admit_create_metadata(&metadata, required)?,
            None => {
                self.provision_token_set_metadata(&path, &caller, required).await?;
                let observed = self
                    .openbao_metadata_at(&path, &caller)
                    .await
                    .map_err(|_| TokenSetCreateError::Unavailable)?
                    .ok_or(TokenSetCreateError::Unavailable)?;
                admit_create_metadata(&observed, required)?;
            }
        }

        let endpoint = self
            .endpoint_for(OpenBaoEndpoint::Data, &path)
            .map_err(|_| TokenSetCreateError::Unavailable)?;
        let request = OpenBaoConditionalWrite {
            options: OpenBaoWriteOptions { cas: 0 },
            data: OpenBaoWriteRequestData { value: value.as_str() },
        };
        match send_json::<OpenBaoWriteResponse>(caller.authorize(self.http.post(endpoint)).json(&request)).await {
            Ok(response) if response.data.version == 1 => {
                Ok(TokenSetRef::new(locator.clone(), CredentialVersion::initial()))
            }
            Ok(_) => Err(TokenSetCreateError::OutcomeUnknown),
            Err(OpenBaoCallError::Status {
                status: StatusCode::BAD_REQUEST,
                ..
            }) => match self.openbao_metadata_at(&path, &caller).await {
                Ok(Some(observed)) if observed.data.current_version > 0 => Err(TokenSetCreateError::AlreadyExists),
                _ => Err(TokenSetCreateError::OutcomeUnknown),
            },
            Err(OpenBaoCallError::Status {
                status: StatusCode::FORBIDDEN | StatusCode::NOT_FOUND,
                ..
            }) => Err(TokenSetCreateError::Unavailable),
            Err(_) => Err(TokenSetCreateError::OutcomeUnknown),
        }
    }
}

impl SecretStoreTokenSetGet for OpenBaoSecretStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        let token = self
            .token()
            .await
            .map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?;
        let caller = OpenBaoCaller::correlated(token, correlation_id.clone());
        let path = OpenBaoSecretPath::TokenSet(token_set.locator().clone());
        let metadata = self
            .openbao_metadata_at(&path, &caller)
            .await
            .map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?
            .ok_or_else(|| TokenSetStoreError::Missing {
                token_set: token_set.clone(),
            })?;
        let status = metadata.data.status(token_set.version(), Utc::now()).ok_or_else(|| {
            TokenSetStoreError::VersionMissing {
                token_set: token_set.clone(),
            }
        })?;
        if !status.is_readable() {
            return Err(TokenSetStoreError::Unreadable {
                token_set: token_set.clone(),
                status,
            });
        }

        let mut url = self.endpoint_for(OpenBaoEndpoint::Data, &path).map_err(|error| {
            TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            }
        })?;
        url.query_pairs_mut()
            .append_pair("version", &token_set.version().get().to_string());
        let response: OpenBaoReadResponse = send_json(caller.authorize(self.http.get(url))).await.map_err(|error| {
            TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            }
        })?;
        let value =
            SecretString::new(response.data.data.value).map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?;
        Ok(SecretMaterial::plaintext(value))
    }
}

impl SecretStoreTokenSetCompareAndSet for OpenBaoSecretStore {
    async fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        value: SecretString,
        correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetRef, SecretStoreCasError> {
        if expected.locator().create_policy() != TokenSetCreatePolicy::Live {
            return Err(SecretStoreCasError::StoragePolicy);
        }
        let token = self.token().await.map_err(|_| SecretStoreCasError::Unavailable)?;
        let caller = OpenBaoCaller::correlated(token, correlation_id.clone());
        let path = OpenBaoSecretPath::TokenSet(expected.locator().clone());
        let version = self
            .compare_and_set_at(&path, expected.version(), &value, &caller)
            .await?;
        Ok(TokenSetRef::new(expected.locator().clone(), version))
    }
}

impl SecretStoreTokenSetDestroy for OpenBaoSecretStore {
    async fn destroy_token_set(
        &self,
        token_set: &TokenSetRef,
        reason: &SecretDestroyReason,
    ) -> Result<(), TokenSetStoreError> {
        let caller = self
            .caller()
            .await
            .map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?;
        self.destroy_token_set_as(token_set, reason, &caller).await
    }
}

impl OpenBaoSecretStore {
    pub(crate) async fn destroy_token_set_as(
        &self,
        token_set: &TokenSetRef,
        reason: &SecretDestroyReason,
        caller: &OpenBaoCaller,
    ) -> Result<(), TokenSetStoreError> {
        let path = OpenBaoSecretPath::TokenSet(token_set.locator().clone());
        let metadata = self
            .openbao_metadata_at(&path, caller)
            .await
            .map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?
            .ok_or_else(|| TokenSetStoreError::Missing {
                token_set: token_set.clone(),
            })?;
        if metadata.data.status(token_set.version(), Utc::now()).is_none() {
            return Err(TokenSetStoreError::VersionMissing {
                token_set: token_set.clone(),
            });
        }
        info!(token_set = %token_set, reason = %reason, "destroying token-set material in OpenBao");

        let versions: Vec<u64> = (1..=metadata.data.current_version).collect();
        let endpoint = self.endpoint_for(OpenBaoEndpoint::Destroy, &path).map_err(|error| {
            TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            }
        })?;
        send_empty(
            caller
                .authorize(self.http.post(endpoint))
                .json(&OpenBaoVersionsRequest { versions: &versions }),
        )
        .await
        .map_err(|error| TokenSetStoreError::BackendUnavailable {
            message: error.to_string(),
        })
    }
}

impl SecretStoreRevoke for OpenBaoSecretStore {
    type Error = SecretStoreError;

    async fn revoke(&self, credential: &CredentialRef) -> Result<(), Self::Error> {
        let caller = self.caller().await?;
        let metadata = self.openbao_metadata_as(credential, &caller).await?;
        match metadata.data.status(credential.version(), Utc::now()) {
            None => {
                return Err(SecretStoreError::Missing {
                    credential: credential.clone(),
                });
            }
            Some(CredentialStatus::Destroyed) => {
                return Err(SecretStoreError::Unwritable {
                    credential: credential.clone(),
                    status: CredentialStatus::Destroyed,
                });
            }
            Some(_) => {}
        }

        let versions: Vec<u64> = (1..=metadata.data.current_version).collect();

        send_empty(
            caller
                .authorize(
                    self.http
                        .post(self.endpoint(OpenBaoEndpoint::Delete, &credential.key())?),
                )
                .json(&OpenBaoVersionsRequest { versions: &versions }),
        )
        .await
        .map_err(OpenBaoCallError::into_store_error)
    }
}

impl SecretStoreDestroy for OpenBaoSecretStore {
    type Error = SecretStoreError;

    async fn destroy(&self, credential: &CredentialRef, reason: &SecretDestroyReason) -> Result<(), Self::Error> {
        let caller = self.caller().await?;
        let metadata = self.openbao_metadata_as(credential, &caller).await?;
        if metadata.data.status(credential.version(), Utc::now()).is_none() {
            return Err(SecretStoreError::Missing {
                credential: credential.clone(),
            });
        }
        info!(credential = %credential, reason = %reason, "destroying credential material in OpenBao");

        let versions: Vec<u64> = (1..=metadata.data.current_version).collect();

        send_empty(
            caller
                .authorize(
                    self.http
                        .post(self.endpoint(OpenBaoEndpoint::Destroy, &credential.key())?),
                )
                .json(&OpenBaoVersionsRequest { versions: &versions }),
        )
        .await
        .map_err(OpenBaoCallError::into_store_error)
    }
}

impl SecretStoreMetadata for OpenBaoSecretStore {
    type Error = SecretStoreError;

    async fn metadata(&self, credential: &CredentialRef) -> Result<CredentialMetadata, Self::Error> {
        self.metadata_as(credential, &self.caller().await?).await
    }
}

impl OpenBaoSecretStore {
    /// The single CAS write path for credentials and token sets.
    ///
    /// Both ports must reach OpenBao the same way: read the exact path's
    /// metadata, require the caller's version to be the active one under
    /// `cas_required` with two retained versions, then send that version in
    /// `options.cas`. Only the path and the returned reference differ.
    async fn compare_and_set_at(
        &self,
        path: &OpenBaoSecretPath,
        expected: CredentialVersion,
        value: &SecretString,
        caller: &OpenBaoCaller,
    ) -> Result<CredentialVersion, SecretStoreCasError> {
        let metadata = self
            .openbao_metadata_at(path, caller)
            .await
            .map_err(|_| SecretStoreCasError::Unavailable)?
            .ok_or(SecretStoreCasError::VersionConflict)?;
        let expected_version = expected.get();
        if metadata.data.current_version != expected_version {
            return Err(SecretStoreCasError::VersionConflict);
        }
        if metadata.data.status(expected, Utc::now()) != Some(CredentialStatus::Active) {
            return Err(SecretStoreCasError::NotWritable);
        }
        if !metadata.data.cas_required || metadata.data.max_versions != 2 {
            return Err(SecretStoreCasError::StoragePolicy);
        }
        let next = expected_version
            .checked_add(1)
            .ok_or(SecretStoreCasError::NotWritable)?;
        let endpoint = self
            .endpoint_for(OpenBaoEndpoint::Data, path)
            .map_err(|_| SecretStoreCasError::Unavailable)?;
        let request = OpenBaoConditionalWrite {
            options: OpenBaoWriteOptions { cas: expected_version },
            data: OpenBaoWriteRequestData { value: value.as_str() },
        };
        match send_json::<OpenBaoWriteResponse>(caller.authorize(self.http.post(endpoint)).json(&request)).await {
            Ok(response) if response.data.version == next => {
                CredentialVersion::new(next).map_err(|_| SecretStoreCasError::OutcomeUnknown)
            }
            Err(OpenBaoCallError::Status {
                status: StatusCode::BAD_REQUEST,
                ..
            }) => match self.openbao_metadata_at(path, caller).await {
                Ok(Some(observed)) if observed.data.current_version != expected_version => {
                    Err(SecretStoreCasError::VersionConflict)
                }
                _ => Err(SecretStoreCasError::OutcomeUnknown),
            },
            _ => Err(SecretStoreCasError::OutcomeUnknown),
        }
    }

    /// Reads a credential's material as `caller`, refusing a version that is
    /// no longer readable before the material is ever fetched.
    pub(crate) async fn read_material(
        &self,
        credential: &CredentialRef,
        caller: &OpenBaoCaller,
    ) -> Result<SecretMaterial, SecretStoreError> {
        let metadata = self.metadata_as(credential, caller).await?;
        let status = metadata.status();
        if !status.is_readable() {
            return Err(SecretStoreError::Unreadable {
                credential: credential.clone(),
                status,
            });
        }

        let mut url = self.endpoint(OpenBaoEndpoint::Data, &credential.key())?;
        url.query_pairs_mut()
            .append_pair("version", &credential.version().get().to_string());
        let response: OpenBaoReadResponse = send_json(caller.authorize(self.http.get(url)))
            .await
            .map_err(OpenBaoCallError::into_store_error)?;
        let value =
            SecretString::new(response.data.data.value).map_err(|error| self.backend_error(error.to_string()))?;
        Ok(SecretMaterial::plaintext(value))
    }

    async fn metadata_as(
        &self,
        credential: &CredentialRef,
        caller: &OpenBaoCaller,
    ) -> Result<CredentialMetadata, SecretStoreError> {
        let metadata = self.openbao_metadata_as(credential, caller).await?;
        let status =
            metadata
                .data
                .status(credential.version(), Utc::now())
                .ok_or_else(|| SecretStoreError::Missing {
                    credential: credential.clone(),
                })?;

        let fingerprint = fingerprint::digest(
            "openbao",
            format!(
                "{}#{}",
                self.metadata_path(&credential.key()),
                credential.version().get()
            ),
        )
        .map_err(|error| self.backend_error(error.to_string()))?;

        Ok(CredentialMetadata::new(credential.clone(), status, fingerprint))
    }

    #[cfg(test)]
    async fn openbao_metadata(&self, credential: &CredentialRef) -> Result<OpenBaoMetadataResponse, SecretStoreError> {
        self.openbao_metadata_as(credential, &self.caller().await?).await
    }

    async fn openbao_metadata_as(
        &self,
        credential: &CredentialRef,
        caller: &OpenBaoCaller,
    ) -> Result<OpenBaoMetadataResponse, SecretStoreError> {
        self.openbao_metadata_at(&OpenBaoSecretPath::Credential(credential.key()), caller)
            .await
            .map_err(OpenBaoCallError::into_store_error)?
            .ok_or_else(|| SecretStoreError::Missing {
                credential: credential.clone(),
            })
    }

    /// Reads metadata at one exact path. `Ok(None)` is an authoritative
    /// absence: the caller decides whether that means "not created yet" or a
    /// conflict, rather than inferring it from a failed write.
    async fn openbao_metadata_at(
        &self,
        path: &OpenBaoSecretPath,
        caller: &OpenBaoCaller,
    ) -> Result<Option<OpenBaoMetadataResponse>, OpenBaoCallError> {
        let endpoint = self.endpoint_for(OpenBaoEndpoint::Metadata, path)?;
        match send_json(caller.authorize(self.http.get(endpoint))).await {
            Ok(metadata) => Ok(Some(metadata)),
            Err(OpenBaoCallError::Status {
                status: StatusCode::NOT_FOUND,
                ..
            }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Provisions a fresh token-set key's KV v2 policy before its first write.
    ///
    /// A policy cannot provision metadata, so the runtime writes it once when
    /// the metadata read proves the key has no configuration yet. Existing
    /// conflicting metadata is never rewritten.
    async fn provision_token_set_metadata(
        &self,
        path: &OpenBaoSecretPath,
        caller: &OpenBaoCaller,
        policy: TokenSetCreatePolicy,
    ) -> Result<(), TokenSetCreateError> {
        let endpoint = self
            .endpoint_for(OpenBaoEndpoint::Metadata, path)
            .map_err(|_| TokenSetCreateError::Unavailable)?;
        let request = OpenBaoMetadataPolicyRequest {
            cas_required: policy.cas_required().then_some(true),
            max_versions: policy.max_versions(),
        };
        send_empty(caller.authorize(self.http.post(endpoint)).json(&request))
            .await
            .map_err(|_| TokenSetCreateError::Unavailable)
    }

    async fn describe_stored(&self, credential: &CredentialRef, caller: &OpenBaoCaller) {
        if let Err(error) = self.write_custom_metadata(credential, caller).await {
            warn!(credential = %credential, error = %error, "stored credential version without its OpenBao custom metadata");
        }
    }

    async fn write_custom_metadata(
        &self,
        credential: &CredentialRef,
        caller: &OpenBaoCaller,
    ) -> Result<(), SecretStoreError> {
        send_empty(
            caller
                .authorize(
                    self.http
                        .post(self.endpoint(OpenBaoEndpoint::Metadata, &credential.key())?),
                )
                .json(&OpenBaoCustomMetadataRequest::new(credential, Utc::now())),
        )
        .await
        .map_err(OpenBaoCallError::into_store_error)
    }
}

#[derive(Clone, Copy)]
enum OpenBaoEndpoint {
    Data,
    Delete,
    Destroy,
    Metadata,
}

impl OpenBaoEndpoint {
    fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Delete => "delete",
            Self::Destroy => "destroy",
            Self::Metadata => "metadata",
        }
    }
}

/// The exact managed path one operation addresses.
///
/// Static secrets and token sets cannot fall back to ingress credential paths.
#[derive(Clone, Debug, Eq, PartialEq)]
enum OpenBaoSecretPath {
    Credential(CredentialKey),
    Static(CredentialKey),
    TokenSet(TokenSetLocator),
}

impl OpenBaoSecretPath {
    fn encoded(&self) -> String {
        let segments = match self {
            Self::Credential(key) => CredentialPath::new(key.clone()).segments().to_vec(),
            Self::Static(key) => vec![
                "trogonai".to_owned(),
                key.owner_id().as_str().to_owned(),
                "static-secrets".to_owned(),
                key.credential_id().to_string(),
            ],
            Self::TokenSet(locator) => locator.segments(),
        };
        segments
            .iter()
            .map(|segment| encode_path_segment(segment))
            .collect::<Vec<_>>()
            .join("/")
    }
}

#[derive(Serialize)]
struct OpenBaoWriteRequest<'a> {
    data: OpenBaoWriteRequestData<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<OpenBaoWriteOptions>,
}

impl<'a> OpenBaoWriteRequest<'a> {
    fn new(value: &'a SecretString) -> Self {
        Self {
            data: OpenBaoWriteRequestData { value: value.as_str() },
            options: None,
        }
    }

    /// Writes only while `version` is still the current one.
    fn check_and_set(self, version: CredentialVersion) -> Self {
        Self {
            options: Some(OpenBaoWriteOptions { cas: version.get() }),
            ..self
        }
    }
}

#[derive(Serialize)]
struct OpenBaoWriteOptions {
    cas: u64,
}

#[derive(Serialize)]
struct OpenBaoWriteRequestData<'a> {
    value: &'a str,
}

#[derive(Serialize)]
struct OpenBaoConditionalWrite<'a> {
    options: OpenBaoWriteOptions,
    data: OpenBaoWriteRequestData<'a>,
}

#[derive(Serialize)]
struct OpenBaoMetadataPolicyRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    cas_required: Option<bool>,
    max_versions: u64,
}

#[derive(Serialize)]
struct OpenBaoVersionsRequest<'a> {
    versions: &'a [u64],
}

#[derive(Serialize)]
struct OpenBaoCustomMetadataRequest<'a> {
    custom_metadata: OpenBaoCustomMetadata<'a>,
}

impl<'a> OpenBaoCustomMetadataRequest<'a> {
    fn new(credential: &'a CredentialRef, created_at: DateTime<Utc>) -> Self {
        Self {
            custom_metadata: OpenBaoCustomMetadata {
                created_at: created_at.to_rfc3339(),
                credential_id: credential.id().to_string(),
                credential_kind: credential.kind().as_str(),
                current_version: credential.version().get().to_string(),
                owner_id: credential.owner_id().as_str(),
            },
        }
    }
}

#[derive(Serialize)]
struct OpenBaoCustomMetadata<'a> {
    created_at: String,
    credential_id: String,
    credential_kind: &'a str,
    current_version: String,
    owner_id: &'a str,
}

#[derive(Deserialize)]
struct OpenBaoWriteResponse {
    data: OpenBaoWriteData,
}

#[derive(Deserialize)]
struct OpenBaoWriteData {
    version: u64,
}

impl OpenBaoWriteData {
    fn version(&self) -> Result<CredentialVersion, SecretStoreError> {
        CredentialVersion::new(self.version).map_err(|error| SecretStoreError::BackendUnavailable {
            message: error.to_string(),
        })
    }
}

#[derive(Deserialize)]
struct OpenBaoReadResponse {
    data: OpenBaoReadData,
}

#[derive(Deserialize)]
struct OpenBaoReadData {
    data: OpenBaoSecretValue,
}

#[derive(Deserialize)]
struct OpenBaoSecretValue {
    value: String,
}

#[derive(Deserialize)]
struct OpenBaoStaticReadResponse {
    data: OpenBaoStaticReadData,
}

#[derive(Deserialize)]
struct OpenBaoStaticReadData {
    data: OpenBaoSecretValue,
    metadata: OpenBaoStaticReadMetadata,
}

#[derive(Deserialize)]
struct OpenBaoStaticReadMetadata {
    version: u64,
    destroyed: bool,
    #[serde(deserialize_with = "deserialize_deletion_time")]
    deletion_time: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct OpenBaoMetadataResponse {
    data: OpenBaoMetadata,
}

#[derive(Deserialize)]
struct OpenBaoMetadata {
    #[serde(default)]
    current_version: u64,
    #[serde(default)]
    cas_required: bool,
    #[serde(default)]
    max_versions: u64,
    #[serde(default)]
    versions: BTreeMap<String, OpenBaoVersionMetadata>,
    #[serde(default)]
    #[allow(dead_code, reason = "populated for reconciliation tooling; read from tests today")]
    custom_metadata: Option<BTreeMap<String, String>>,
}

fn admit_create_metadata(
    metadata: &OpenBaoMetadataResponse,
    policy: TokenSetCreatePolicy,
) -> Result<(), TokenSetCreateError> {
    if metadata.data.current_version > 0 {
        return Err(TokenSetCreateError::AlreadyExists);
    }
    if !metadata.data.versions.is_empty() || !metadata.data.satisfies(policy) {
        return Err(TokenSetCreateError::StoragePolicy { policy });
    }
    Ok(())
}

impl OpenBaoMetadata {
    fn satisfies(&self, policy: TokenSetCreatePolicy) -> bool {
        self.max_versions == policy.max_versions() && (!policy.cas_required() || self.cas_required)
    }

    fn status(&self, version: CredentialVersion, now: DateTime<Utc>) -> Option<CredentialStatus> {
        let metadata = self.versions.get(&version.get().to_string())?;
        let status = if metadata.destroyed {
            CredentialStatus::Destroyed
        } else if metadata.deletion_time.is_some_and(|deletion_time| deletion_time <= now) {
            CredentialStatus::Revoked
        } else if version.get() == self.current_version {
            CredentialStatus::Active
        } else {
            CredentialStatus::Previous
        };
        Some(status)
    }
}

#[derive(Deserialize)]
struct OpenBaoVersionMetadata {
    #[serde(default, deserialize_with = "deserialize_deletion_time")]
    deletion_time: Option<DateTime<Utc>>,
    #[serde(default)]
    destroyed: bool,
}

fn deserialize_deletion_time<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    if raw.is_empty() {
        return Ok(None);
    }
    DateTime::parse_from_rfc3339(&raw)
        .map(|deletion_time| Some(deletion_time.with_timezone(&Utc)))
        .map_err(serde::de::Error::custom)
}

fn credential_path(key: &CredentialKey) -> String {
    CredentialPath::new(key.clone())
        .segments()
        .map(|segment| encode_path_segment(&segment))
        .join("/")
}

fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests;
