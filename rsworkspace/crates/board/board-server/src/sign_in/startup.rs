//! Starting browser sign-in. Configuration and the client secret are checked before Board serves, so a mistake there
//! stops startup. The IdP and the session buckets are reached in the background instead: while either is down the
//! bearer API keeps serving and sign-in stays pending (ADR 0018).

use std::{future::Future, sync::Arc, time::Duration};

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl},
};
use anyhow::Context as _;

use super::config::{ClientSecret, SignInConfig};
use super::constants::{CLIENT_SECRET_FILE, SETUP_RETRY_CEILING, SETUP_RETRY_INITIAL};
use super::provider::{self, ProviderError, ProviderMetadata};
use super::routes::{BrowserSignIn, SignInReadiness, SignInSetup};
use super::secrets::BindingKey;

/// Sign-in settings that passed every check Board can make without the network.
pub struct PreparedSignIn {
    config: SignInConfig,
    client_secret: ClientSecret,
    issuer: OidcIssuerUrl,
    tenant: AudienceAccount,
    http: reqwest::Client,
}

/// Why reaching the IdP or the session store did not make sign-in ready.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// The IdP or NATS may come back, so another attempt is worth making.
    #[error(transparent)]
    Transient(anyhow::Error),
    /// The IdP answered with metadata Board can never use; only a configuration change and a restart fix it.
    #[error(transparent)]
    Permanent(anyhow::Error),
}

impl From<ProviderError> for SetupError {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::Discovery(_) | ProviderError::Document(_) => Self::Transient(error.into()),
            _ => Self::Permanent(error.into()),
        }
    }
}

/// Exponential backoff with jitter between attempts to make sign-in ready.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    pub initial: Duration,
    pub ceiling: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: SETUP_RETRY_INITIAL,
            ceiling: SETUP_RETRY_CEILING,
        }
    }
}

impl Backoff {
    /// The wait after `attempt` failed attempts: the doubled delay capped at the ceiling, then drawn from its upper
    /// half so replicas that failed together do not retry together.
    pub fn delay(self, attempt: u32) -> Duration {
        let full = self
            .initial
            .saturating_mul(2_u32.saturating_pow(attempt))
            .min(self.ceiling);
        let jitter = getrandom::u32().map_or(0.0, |random| f64::from(random) / f64::from(u32::MAX));
        full.mul_f64(0.5 + jitter / 2.0)
    }
}

impl PreparedSignIn {
    /// Reads the client secret and checks every setting that needs no network. Any error here is a configuration
    /// error and must stop startup.
    pub async fn prepare(config: SignInConfig, issuer: &str, tenant: &str) -> anyhow::Result<Self> {
        Self::prepare_for(config, OidcIssuerUrl::parse(issuer)?, tenant).await
    }

    /// [`Self::prepare`] for an issuer that is already parsed.
    pub(super) async fn prepare_for(config: SignInConfig, issuer: OidcIssuerUrl, tenant: &str) -> anyhow::Result<Self> {
        let contents = tokio::fs::read_to_string(&config.client_secret_file)
            .await
            .with_context(|| format!("reading the file named by {CLIENT_SECRET_FILE}"))?;
        let client_secret = ClientSecret::parse(&contents)?;
        BindingKey::new(&client_secret)
            .ok_or_else(|| anyhow::anyhow!("the OIDC client secret cannot key the browser binding"))?;
        Ok(Self {
            config,
            client_secret,
            issuer,
            tenant: AudienceAccount::try_new(tenant)?,
            http: provider::http_client()?,
        })
    }

    /// Sign-in for these settings, pending until [`Self::run`] makes it ready.
    pub fn readiness(&self) -> SignInReadiness {
        SignInReadiness::pending(self.config.public_url.clone())
    }

    /// Discovers the IdP, loads its key set and opens the session buckets once.
    pub async fn connect(&self, js: &async_nats::jetstream::Context) -> Result<BrowserSignIn, SetupError> {
        let provider = ProviderMetadata::discover(&self.http, &self.issuer, self.config.token_auth_method).await?;
        // A JWKS failure is retried even when it comes from a misconfigured IdP: retrying is harmless, and the
        // issuer and endpoint checks above already caught the metadata that can never work.
        let id_tokens =
            JwksOidcVerifier::discover(self.issuer.clone(), vec![self.config.client_id.as_str().to_owned()])
                .await
                .map_err(|error| SetupError::Transient(error.into()))?;
        // Discovery only names `jwks_uri`. Without loading the keys once, sign-in would turn ready while no callback
        // could verify its ID token.
        id_tokens
            .check_keys()
            .await
            .map_err(|error| SetupError::Transient(anyhow::Error::from(error).context("loading the IdP key set")))?;
        BrowserSignIn::open(
            js,
            SignInSetup {
                public_url: self.config.public_url.clone(),
                client_id: self.config.client_id.clone(),
                client_secret: self.client_secret.clone(),
                session_lifetime: self.config.session_lifetime,
                issuer: self.issuer.clone(),
                provider,
                id_tokens: Arc::new(id_tokens),
                tenant: self.tenant.clone(),
                http: self.http.clone(),
            },
        )
        .await
        .map_err(SetupError::Transient)
    }

    /// Retries [`Self::connect`] until sign-in is ready or the IdP's metadata proves unusable.
    pub async fn run(self, js: async_nats::jetstream::Context, readiness: SignInReadiness) {
        until_ready(&readiness, Backoff::default(), || self.connect(&js)).await;
    }
}

/// Calls `connect` until it succeeds, then makes `readiness` ready. A permanent failure ends the attempts and leaves
/// sign-in pending rather than stopping Board: the bearer API has nothing to do with the IdP's browser metadata.
pub async fn until_ready<F, Fut>(readiness: &SignInReadiness, backoff: Backoff, connect: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<BrowserSignIn, SetupError>>,
{
    if let Some((sign_in, attempt)) = connect_with_retry(backoff, connect).await {
        tracing::info!(redirect_uri = %sign_in.redirect_uri(), attempt, "browser sign-in enabled");
        readiness.set(Arc::new(sign_in));
    }
}

#[cfg(unix)]
impl super::TailscaleSignIn {
    pub async fn run(self: Arc<Self>, js: async_nats::jetstream::Context) {
        if let Some(((), attempt)) = connect_with_retry(Backoff::default(), || async {
            self.connect(&js).await.map_err(SetupError::Transient)
        })
        .await
        {
            tracing::info!(attempt, "Tailscale browser sign-in enabled");
        }
    }
}

async fn connect_with_retry<T, F, Fut>(backoff: Backoff, mut connect: F) -> Option<(T, u32)>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, SetupError>>,
{
    let mut attempt: u32 = 0;
    loop {
        match connect().await {
            Ok(value) => return Some((value, attempt)),
            Err(SetupError::Permanent(error)) => {
                tracing::error!(
                    error = format!("{error:#}"),
                    "browser sign-in configuration is unusable; sign-in stays unavailable until it is fixed and \
                     Board restarts"
                );
                return None;
            }
            Err(SetupError::Transient(error)) => {
                let delay = backoff.delay(attempt);
                tracing::warn!(
                    error = format!("{error:#}"),
                    attempt,
                    retry_in_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    "browser sign-in unavailable; will retry"
                );
                tokio::time::sleep(delay).await;
                attempt = attempt.saturating_add(1);
            }
        }
    }
}
