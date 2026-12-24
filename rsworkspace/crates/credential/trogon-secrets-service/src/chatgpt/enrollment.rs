//! One loopback consent attempt per configured personal account. Only an
//! opaque receipt returns to the Console. The callback stays in Secrets.
use super::*;
use async_nats::jetstream::kv;
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use std::sync::Arc;
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
use trogon_semconv::span::{FINISH_ENROLLMENT, START_ENROLLMENT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Register,
    Reconnect,
}

fn trace<T>(result: &Result<T, Error>, success: &'static str) {
    let outcome = result.as_ref().err().map_or(success, Error::outcome);
    tracing::info!(oauth.outcome = outcome, "ChatGPT enrollment");
}

#[derive(Serialize)]
pub struct AccountScope<'a> {
    pub organization: &'a str,
    pub environment: &'a str,
    pub tenant: &'a str,
    pub project: &'a str,
    pub owner: &'a str,
    pub slot: &'a str,
}

pub struct Account {
    store: kv::Store,
    key: String,
    provider: ChatGpt,
    host_id: String,
    name: String,
    origin: String,
    published_loopback: Option<u16>,
    pending: Mutex<Option<Pending>>,
}

struct Pending {
    binding: [u8; 32],
    attempt: Arc<Mutex<Attempt>>,
    listener: JoinHandle<()>,
    expires: Instant,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

struct Attempt {
    authorization: Option<Authorization>,
    callback: Option<Result<Zeroizing<String>, Error>>,
    host: String,
    finish: String,
    receipt: String,
}

impl Attempt {
    fn expire(&mut self) {
        if self.authorization.take().is_some() {
            self.callback.take();
            tracing::info!(oauth.outcome = Error::Timeout.outcome(), "ChatGPT enrollment");
        }
    }
}

impl Account {
    pub fn new(
        store: kv::Store,
        scope: AccountScope<'_>,
        provider: ChatGpt,
        host_id: String,
        name: String,
        origin: String,
    ) -> Result<Self, Error> {
        let url = Url::parse(&origin).map_err(|_| Error::Configuration)?;
        if url.scheme() != "https"
            || !matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
            || url.origin().ascii_serialization() != origin
            || [
                scope.organization,
                scope.environment,
                scope.tenant,
                scope.project,
                scope.owner,
                scope.slot,
            ]
            .iter()
            .any(|part| part.trim().is_empty())
        {
            return Err(Error::Configuration);
        }
        let bytes = serde_json::to_vec(&(&provider.issuer, &host_id, scope)).map_err(|_| Error::Configuration)?;
        let key = URL_SAFE_NO_PAD.encode(Sha256::digest(bytes));
        Ok(Self {
            store,
            key,
            provider,
            host_id,
            name,
            origin,
            published_loopback: None,
            pending: Mutex::new(None),
        })
    }

    /// The local Docker demo publishes this port exclusively on host loopback.
    /// The authorization server and Host validation still use the exact loopback URI.
    #[cfg(feature = "test-support")]
    pub fn published_loopback(mut self, port: u16) -> Result<Self, Error> {
        if port < 1024 {
            return Err(Error::Configuration);
        }
        self.published_loopback = Some(port);
        Ok(self)
    }

    pub async fn registration(&self) -> Result<Option<Registration>, Error> {
        let Some(entry) = self.store.entry(&self.key).await.map_err(|_| Error::Configuration)? else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Err(Error::Configuration);
        }
        let saved: Registration = serde_json::from_slice(&entry.value).map_err(|_| Error::Configuration)?;
        saved.validate()?;
        Ok(Some(saved))
    }

    /// Import only metadata from an already verified installation, or pin
    /// the first verified grant. A concurrent winner must match exactly.
    pub async fn pin(&self, registration: &Registration) -> Result<(), Error> {
        registration.validate()?;
        let data = serde_json::to_vec(registration).map_err(|_| Error::Configuration)?;
        match self.store.create(&self.key, data.into()).await {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                if self.registration().await?.as_ref() == Some(registration) {
                    Ok(())
                } else {
                    Err(Error::AccountMismatch)
                }
            }
            Err(_) => Err(Error::Configuration),
        }
    }

    #[tracing::instrument(name = START_ENROLLMENT, skip_all, fields(oauth.intent = ?intent))]
    pub async fn begin(&self, binding: [u8; 32], intent: Intent) -> Result<String, Error> {
        let result = self.start(binding, intent).await;
        trace(&result, "started");
        result
    }

    async fn start(&self, binding: [u8; 32], intent: Intent) -> Result<String, Error> {
        let mut pending = self.pending.lock().await;
        if let Some(current) = pending.as_ref() {
            if current.expires > Instant::now() {
                return Err(Error::Callback);
            }
            current.attempt.lock().await.expire();
            pending.take();
        }
        let existing = self.registration().await?;
        match (intent, existing.is_some()) {
            (Intent::Register, true) => return Err(Error::AlreadyRegistered),
            (Intent::Reconnect, false) => return Err(Error::RegistrationRequired),
            _ => {}
        }
        let address = self
            .published_loopback
            .map_or(("127.0.0.1", 0), |port| ("0.0.0.0", port));
        let listener = TcpListener::bind(address).await.map_err(|_| Error::Configuration)?;
        let host = format!(
            "127.0.0.1:{}",
            listener.local_addr().map_err(|_| Error::Configuration)?.port()
        );
        let redirect = format!("http://{host}/auth/callback");
        let auth = self
            .provider
            .authorize(&self.host_id, &self.name, &redirect, existing)?;
        let expires = auth.started + ATTEMPT_TTL;
        let location = auth.location().to_owned();
        let attempt = Arc::new(Mutex::new(Attempt {
            authorization: Some(auth),
            callback: None,
            host,
            finish: format!("{}/auth/provider/callback", self.origin),
            receipt: random()?,
        }));
        let app = Router::new()
            .route("/auth/callback", get(callback))
            .with_state(attempt.clone());
        let state = attempt.clone();
        let listener = tokio::spawn(async move {
            if tokio::time::timeout_at(expires, async { axum::serve(listener, app).await })
                .await
                .is_err()
            {
                state.lock().await.expire();
            }
        });
        *pending = Some(Pending {
            binding,
            attempt,
            listener,
            expires,
        });
        Ok(location)
    }

    pub async fn expire(&self, binding: [u8; 32]) -> bool {
        let mut pending = self.pending.lock().await;
        let Some(current) = pending.as_ref() else { return false };
        if Instant::now() < current.expires
            || constant_time::verify_slices_are_equal(&current.binding, &binding).is_err()
        {
            return false;
        }
        current.attempt.lock().await.expire();
        pending.take();
        true
    }

    #[tracing::instrument(name = FINISH_ENROLLMENT, skip_all)]
    pub async fn finish(&self, binding: [u8; 32], receipt: &str) -> Result<Grant, Error> {
        let result = self.complete(binding, receipt).await;
        trace(&result, "authorized");
        result
    }

    async fn check_registration(&self, expected: Option<&Registration>) -> Result<(), Error> {
        match (expected, self.registration().await?) {
            (None, Some(_)) => Err(Error::AlreadyRegistered),
            (Some(_), None) => Err(Error::RegistrationRequired),
            (Some(expected), Some(saved)) if *expected != saved => Err(Error::AccountMismatch),
            _ => Ok(()),
        }
    }

    async fn complete(&self, binding: [u8; 32], receipt: &str) -> Result<Grant, Error> {
        let mut pending = self.pending.lock().await;
        let current = pending.as_ref().ok_or(Error::Callback)?;
        if constant_time::verify_slices_are_equal(&current.binding, &binding).is_err() {
            return Err(Error::Callback);
        }
        let (auth, callback) = {
            let mut state = current.attempt.lock().await;
            constant_time::verify_slices_are_equal(state.receipt.as_bytes(), receipt.as_bytes())
                .map_err(|_| Error::Callback)?;
            if Instant::now() >= current.expires {
                state.expire();
                return Err(Error::Timeout);
            }
            let callback = state.callback.take().ok_or(Error::Callback)?;
            (state.authorization.take().ok_or(Error::Callback)?, callback)
        };
        pending.take();
        let callback = callback?;
        self.check_registration(auth.existing.as_ref()).await?;
        let reconnect = auth.existing.is_some();
        let grant = auth.exchange(&callback).await?;
        if reconnect {
            self.check_registration(Some(&grant.registration)).await?;
        } else {
            self.pin(&grant.registration).await?;
        }
        Ok(grant)
    }
}

async fn callback(State(state): State<Arc<Mutex<Attempt>>>, request: Request) -> Response {
    let result = accept(&mut *state.lock().await, request);
    if result.is_err() {
        tracing::info!(oauth.outcome = Error::Callback.outcome(), "ChatGPT callback rejected");
    }
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CONNECTION, "close"),
        ],
        result,
    )
        .into_response()
}

fn accept(state: &mut Attempt, request: Request) -> Result<Redirect, StatusCode> {
    let invalid = StatusCode::BAD_REQUEST;
    if request.method() != axum::http::Method::GET
        || request.uri().scheme().is_some()
        || !request.headers().get_all(header::HOST).iter().eq([state.host.as_str()])
        || state.callback.is_some()
    {
        return Err(invalid);
    }
    let url = Zeroizing::new(format!("http://{}{}", state.host, request.uri()));
    state.callback = Some(
        match state.authorization.as_ref().ok_or(invalid)?.validate_callback(&url) {
            Ok(()) => Ok(url),
            Err(
                error @ (Error::Denied | Error::WorkspaceScopeDenied | Error::ProviderRejected | Error::ClientMismatch),
            ) => Err(error),
            Err(_) => return Err(invalid),
        },
    );
    Ok(Redirect::to(&format!("{}?receipt={}", state.finish, state.receipt)))
}

#[cfg(test)]
mod tests;
