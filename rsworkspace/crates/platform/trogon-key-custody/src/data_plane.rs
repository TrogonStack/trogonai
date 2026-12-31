//! Production OpenBao KMS data-plane authentication.
//!
//! The native Broker supplies a workload JWT source and the deployment's
//! transport policy. [`OpenBaoDataPlaneAuth`] issues the
//! [`OpenBaoTokenScope::DataPlane`] token source and transport that
//! `NativeConnectorStartup::open_token_set_envelope` accepts. Every login
//! resolves the exact registration access profile, so the endpoint, auth role,
//! namespace, trust roots, and key path stay binding-owned. There is no
//! static-token constructor and no fallback to another login method.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use trogon_key_management_openbao::{DnsResolver, EgressPolicy, JwtAssertionSource};
use trogon_std::ReadFile;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;
use zeroize::Zeroizing;

use crate::openbao_binding_validation::{
    DEFAULT_OPENBAO_TOKEN_LEASE, OpenBaoAuthTransport, OpenBaoCredentialProvider, OpenBaoRegistrationCredential,
    OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport, OpenBaoTokenScope,
};

mod constants;

use constants::MAX_JWT_ASSERTION_BYTES;

/// A JWT-only credential provider for data-plane registrations.
///
/// Certificate-authenticated access is refused instead of falling back to a
/// different workload identity.
#[derive(Clone)]
pub struct JwtWorkloadCredential<J> {
    jwt: J,
}

impl<J> JwtWorkloadCredential<J> {
    pub fn new(jwt: J) -> Self {
        Self { jwt }
    }

    pub fn jwt(&self) -> &J {
        &self.jwt
    }
}

impl<J> std::fmt::Debug for JwtWorkloadCredential<J> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JwtWorkloadCredential([REDACTED])")
    }
}

impl<J> OpenBaoCredentialProvider for JwtWorkloadCredential<J>
where
    J: JwtAssertionSource,
{
    type Error = JwtWorkloadCredentialError<J::Error>;

    async fn credential(
        &self,
        access: &pb::OpenBaoTransitAccess,
    ) -> Result<OpenBaoRegistrationCredential, Self::Error> {
        let method = access
            .authentication
            .as_option()
            .and_then(|authentication| authentication.method.as_ref())
            .ok_or(JwtWorkloadCredentialError::InvalidAccess)?;
        match method {
            pb::open_bao_authentication::Method::Jwt(_) => self
                .jwt
                .assertion()
                .await
                .map(OpenBaoRegistrationCredential::Jwt)
                .map_err(JwtWorkloadCredentialError::Jwt),
            pb::open_bao_authentication::Method::Certificate(_) => {
                Err(JwtWorkloadCredentialError::CertificateUnsupported)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JwtWorkloadCredentialError<E>
where
    E: std::error::Error + 'static,
{
    #[error("OpenBao access has no authentication method")]
    InvalidAccess,
    #[error("OpenBao access requires certificate authentication, not a JWT workload credential")]
    CertificateUnsupported,
    #[error("JWT workload identity source failed: {0}")]
    Jwt(#[source] E),
}

/// Reads a projected workload JWT from a file for each login.
///
/// The file is checked when the source is built and re-read for every token
/// issuance, so the platform can rotate it in place. Only the path appears in
/// `Debug` and errors.
#[derive(Clone)]
pub struct FileJwtAssertion {
    path: Arc<Path>,
    fs: Arc<dyn ReadFile + Send + Sync>,
}

impl FileJwtAssertion {
    pub fn new(path: impl AsRef<Path>, fs: Arc<dyn ReadFile + Send + Sync>) -> Result<Self, FileJwtAssertionError> {
        let source = Self {
            path: Arc::from(path.as_ref()),
            fs,
        };
        source.read_assertion()?;
        Ok(source)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_assertion(&self) -> Result<Zeroizing<String>, FileJwtAssertionError> {
        let contents = self
            .fs
            .read_to_string(&self.path)
            .map_err(|source| FileJwtAssertionError::Unreadable {
                path: self.path.to_path_buf(),
                source,
            })?;
        let assertion = contents.trim();
        if assertion.is_empty() {
            return Err(FileJwtAssertionError::Empty {
                path: self.path.to_path_buf(),
            });
        }
        if !is_compact_jwt(assertion) {
            return Err(FileJwtAssertionError::Invalid {
                path: self.path.to_path_buf(),
            });
        }
        Ok(Zeroizing::new(assertion.to_owned()))
    }
}

impl std::fmt::Debug for FileJwtAssertion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FileJwtAssertion")
            .field("path", &self.path)
            .finish()
    }
}

impl JwtAssertionSource for FileJwtAssertion {
    type Error = FileJwtAssertionError;

    async fn assertion(&self) -> Result<Zeroizing<String>, Self::Error> {
        self.read_assertion()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FileJwtAssertionError {
    #[error("failed to read the OpenBao JWT workload assertion from {}: {source}", path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the OpenBao JWT workload assertion file {} is empty", path.display())]
    Empty { path: PathBuf },
    #[error("the OpenBao JWT workload assertion file {} does not contain one compact JWT", path.display())]
    Invalid { path: PathBuf },
}

/// Composes one data-plane transport and token source for the Broker.
///
/// The token source is always [`OpenBaoTokenScope::DataPlane`]. The transport
/// is built from the deployment's DNS resolver and egress policy, and the
/// credential provider is supplied by the caller so a deployment can use its
/// attested workload identity without a static root token.
#[derive(Clone)]
pub struct OpenBaoDataPlaneAuth<P, F> {
    credentials: P,
    transport: F,
    timeout: Duration,
    max_lease: Duration,
}

impl<P, F> OpenBaoDataPlaneAuth<P, F> {
    pub fn new(credentials: P, transport: F, timeout: Duration) -> Self {
        Self {
            credentials,
            transport,
            timeout,
            max_lease: DEFAULT_OPENBAO_TOKEN_LEASE,
        }
    }

    pub fn with_max_lease(mut self, max_lease: Duration) -> Self {
        self.max_lease = max_lease;
        self
    }

    pub fn credentials(&self) -> &P {
        &self.credentials
    }

    pub fn transport(&self) -> &F {
        &self.transport
    }
}

impl<P, F> OpenBaoDataPlaneAuth<P, F>
where
    P: OpenBaoCredentialProvider + Clone,
    F: OpenBaoAuthTransport + Clone,
{
    /// Builds the data-plane token source over the same transport.
    pub fn token_source(&self) -> OpenBaoRegistrationTokenSource<P, F> {
        OpenBaoRegistrationTokenSource::data_plane(self.credentials.clone(), self.transport.clone(), self.timeout)
            .with_max_lease(self.max_lease)
    }

    /// Returns the transport and token source expected by
    /// `NativeConnectorStartup::open_token_set_envelope`.
    pub fn into_parts(self) -> (F, OpenBaoRegistrationTokenSource<P, F>) {
        let tokens = self.token_source();
        (self.transport, tokens)
    }
}

impl<P, R> OpenBaoDataPlaneAuth<P, OpenBaoRegistrationTransport<R>>
where
    P: OpenBaoCredentialProvider,
    R: DnsResolver + Clone + Send + Sync + 'static,
{
    /// Builds the constrained production transport from the deployment's
    /// resolver and egress policy.
    pub fn with_egress(credentials: P, resolver: R, egress: impl EgressPolicy + 'static, timeout: Duration) -> Self {
        Self::new(
            credentials,
            OpenBaoRegistrationTransport::new(resolver, egress, timeout),
            timeout,
        )
    }
}

impl<J, F> OpenBaoDataPlaneAuth<JwtWorkloadCredential<J>, F>
where
    J: JwtAssertionSource,
    F: OpenBaoAuthTransport + Clone,
{
    /// Builds JWT-only data-plane auth over a caller-supplied transport.
    pub fn from_jwt(jwt: J, transport: F, timeout: Duration) -> Self {
        Self::new(JwtWorkloadCredential::new(jwt), transport, timeout)
    }
}

impl<J, R> OpenBaoDataPlaneAuth<JwtWorkloadCredential<J>, OpenBaoRegistrationTransport<R>>
where
    J: JwtAssertionSource,
    R: DnsResolver + Clone + Send + Sync + 'static,
{
    /// Builds JWT-only data-plane auth over the constrained production
    /// transport.
    pub fn from_jwt_with_egress(jwt: J, resolver: R, egress: impl EgressPolicy + 'static, timeout: Duration) -> Self {
        Self::with_egress(JwtWorkloadCredential::new(jwt), resolver, egress, timeout)
    }
}

impl<P, F> std::fmt::Debug for OpenBaoDataPlaneAuth<P, F> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenBaoDataPlaneAuth")
            .field("credentials", &"[REDACTED]")
            .field("transport", &"[CONFIGURED]")
            .field("scope", &OpenBaoTokenScope::DataPlane)
            .field("timeout", &self.timeout)
            .field("max_lease", &self.max_lease)
            .finish()
    }
}

fn is_compact_jwt(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_JWT_ASSERTION_BYTES {
        return false;
    }
    if !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return false;
    }
    let mut segments = value.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (segments.next(), segments.next(), segments.next(), segments.next())
    else {
        return false;
    };
    is_json_segment(header) && is_json_segment(payload) && is_base64url(signature)
}

fn is_json_segment(segment: &str) -> bool {
    decode_base64url(segment)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|value| value.is_object())
}

fn is_base64url(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'='))
}

fn decode_base64url(segment: &str) -> Result<Vec<u8>, base64::DecodeError> {
    URL_SAFE_NO_PAD.decode(segment).or_else(|_| URL_SAFE.decode(segment))
}
