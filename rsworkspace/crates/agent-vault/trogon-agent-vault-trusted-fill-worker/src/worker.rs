//! One sign-in, from a validated request to an outcome.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;
use trogonai_proto::agent_vault::TrustedFillReplyCase;
use trogonai_proto::agent_vault::TrustedFillRequestCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use crate::cdp::CdpClient;
use crate::directory::BrowserDirectory;
use crate::driver::{FillConfig, SignInDriver};
use crate::failure::FillFailure;
use crate::ledger::Ledger;
use crate::passwords::{PasswordError, PasswordStore};
use crate::request::SignIn;

/// How long a recorded outcome answers a repeat of its key.
pub const DEFAULT_LEDGER_TTL: Duration = Duration::from_secs(15 * 60);

/// Answers trusted-fill requests. Cheap to share behind an `Arc`.
pub struct TrustedFillWorker {
    directory: Arc<dyn BrowserDirectory>,
    passwords: Arc<dyn PasswordStore>,
    config: FillConfig,
    ledger: Ledger,
    sessions: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl TrustedFillWorker {
    pub fn new(directory: Arc<dyn BrowserDirectory>, passwords: Arc<dyn PasswordStore>, config: FillConfig) -> Self {
        Self {
            directory,
            passwords,
            config,
            ledger: Ledger::new(DEFAULT_LEDGER_TTL),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_ledger_ttl(mut self, ttl: Duration) -> Self {
        self.ledger = Ledger::new(ttl);
        self
    }

    /// Answers one request. It never fails: a failure is the reply.
    pub async fn execute(&self, request: proto::TrustedFillRequest) -> proto::TrustedFillReply {
        let result = match request.action {
            Some(TrustedFillRequestCase::SignIn(sign_in)) => self.sign_in_request(&sign_in).await,
            // The worker fills logins only; a contact form needs no secret and no origin rule yet.
            Some(TrustedFillRequestCase::FillContact(_)) => Err(FillFailure::InvalidRequest("fill_contact".to_owned())),
            None => Err(FillFailure::InvalidRequest("action".to_owned())),
        };
        let outcome = match result {
            Ok(()) => TrustedFillReplyCase::Done(Box::default()),
            Err(failure) => {
                tracing::warn!(failure = %failure, "trusted fill did not finish");
                TrustedFillReplyCase::Failed(Box::new(proto::TrustedFillFailed {
                    reason: failure.reason().to_proto(),
                }))
            }
        };
        proto::TrustedFillReply { outcome: Some(outcome) }
    }

    async fn sign_in_request(&self, request: &proto::TrustedFillSignInRequest) -> Result<(), FillFailure> {
        let sign_in = SignIn::parse(request)?;
        self.sign_in(&sign_in).await
    }

    /// Signs in once per idempotency key.
    pub async fn sign_in(&self, sign_in: &SignIn) -> Result<(), FillFailure> {
        self.ledger.once(&sign_in.idempotency_key, self.drive(sign_in)).await
    }

    fn session_lock(&self, session: &str) -> Arc<AsyncMutex<()>> {
        let mut sessions = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if sessions.len() > 1024 {
            sessions.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        sessions.entry(session.to_owned()).or_default().clone()
    }

    async fn drive(&self, sign_in: &SignIn) -> Result<(), FillFailure> {
        let url = self.directory.locate(&sign_in.session_id)?;
        // One form at a time per page: two fills would type into each other.
        let lock = self.session_lock(&sign_in.session_id);
        let _guard = lock.lock().await;
        let mut cdp = CdpClient::connect(&url, self.config.command_timeout)
            .await
            .map_err(|error| FillFailure::BrowserUnavailable(error.to_string()))?;
        let result = self.fill(&mut cdp, sign_in).await;
        cdp.close().await;
        result
    }

    async fn fill(&self, cdp: &mut CdpClient, sign_in: &SignIn) -> Result<(), FillFailure> {
        let mut driver = SignInDriver::new(cdp, &sign_in.allowed_origin, &self.config);
        // The origin is checked before the secret is read, so a page on the
        // wrong origin never causes a read.
        driver.verify_origin().await?;
        let password = self
            .passwords
            .read(&sign_in.secret_ref, sign_in.secret_version)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "the login's secret could not be read");
                match error {
                    PasswordError::NotFound | PasswordError::Unavailable => FillFailure::SecretUnavailable,
                }
            })?;
        driver.fill_and_submit(&sign_in.username, &password).await
    }
}
