//! One sign-in, from a validated request to an outcome.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use trogonai_proto::agent_vault::TrustedFillReplyCase;
use trogonai_proto::agent_vault::TrustedFillRequestCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use crate::cdp::CdpClient;
use crate::directory::BrowserDirectory;
use crate::driver::{FillConfig, SignInDriver};
use crate::failure::FillFailure;
use crate::ledger::FillLedger;
use crate::passwords::{PasswordError, PasswordStore};
use crate::request::{ContactFill, SignIn};

/// Answers trusted-fill requests. Cheap to share behind an `Arc`.
pub struct TrustedFillWorker {
    directory: Arc<dyn BrowserDirectory>,
    passwords: Arc<dyn PasswordStore>,
    config: FillConfig,
    ledger: Arc<dyn FillLedger>,
    sessions: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl TrustedFillWorker {
    /// `ledger` decides which worker types for an idempotency key: use
    /// [`crate::kv_ledger::KvLedger`] wherever more than one worker, or a
    /// restart, can see the same key.
    pub fn new(
        directory: Arc<dyn BrowserDirectory>,
        passwords: Arc<dyn PasswordStore>,
        config: FillConfig,
        ledger: Arc<dyn FillLedger>,
    ) -> Self {
        Self {
            directory,
            passwords,
            config,
            ledger,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Answers one request. It never fails: a failure is the reply.
    pub async fn execute(&self, request: proto::TrustedFillRequest) -> proto::TrustedFillReply {
        let result = match request.action {
            Some(TrustedFillRequestCase::SignIn(sign_in)) => self.sign_in_request(&sign_in).await,
            Some(TrustedFillRequestCase::FillContact(contact)) => self.contact_request(&contact).await,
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

    async fn contact_request(&self, request: &proto::TrustedFillContactRequest) -> Result<(), FillFailure> {
        let contact = ContactFill::parse(request)?;
        self.fill_contact(&contact).await
    }

    /// Signs in once per idempotency key.
    pub async fn sign_in(&self, sign_in: &SignIn) -> Result<(), FillFailure> {
        self.ledger
            .once(&sign_in.idempotency_key, Box::pin(self.drive_sign_in(sign_in)))
            .await
    }

    /// Fills a contact form once per idempotency key.
    pub async fn fill_contact(&self, contact: &ContactFill) -> Result<(), FillFailure> {
        self.ledger
            .once(&contact.idempotency_key, Box::pin(self.drive_contact(contact)))
            .await
    }

    fn session_lock(&self, session: &str) -> Arc<AsyncMutex<()>> {
        let mut sessions = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if sessions.len() > 1024 {
            sessions.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        sessions.entry(session.to_owned()).or_default().clone()
    }

    /// Connects to the session's page. One form at a time per page: two fills
    /// would type into each other, so the guard is held until the fill ends.
    async fn open(&self, session: &str) -> Result<(CdpClient, OwnedMutexGuard<()>), FillFailure> {
        let url = self.directory.locate(session)?;
        let guard = self.session_lock(session).lock_owned().await;
        let cdp = CdpClient::connect(&url, self.config.command_timeout)
            .await
            .map_err(|error| FillFailure::BrowserUnavailable(error.to_string()))?;
        Ok((cdp, guard))
    }

    async fn drive_sign_in(&self, sign_in: &SignIn) -> Result<(), FillFailure> {
        let (mut cdp, _guard) = self.open(&sign_in.session_id).await?;
        let result = self.fill_login(&mut cdp, sign_in).await;
        cdp.close().await;
        result
    }

    async fn drive_contact(&self, contact: &ContactFill) -> Result<(), FillFailure> {
        let (mut cdp, _guard) = self.open(&contact.session_id).await?;
        let result = self.fill_contact_form(&mut cdp, contact).await;
        cdp.close().await;
        result
    }

    async fn fill_contact_form(&self, cdp: &mut CdpClient, contact: &ContactFill) -> Result<(), FillFailure> {
        let mut driver = SignInDriver::new(cdp, &contact.allowed_origin, &self.config);
        driver.verify_origin().await?;
        driver.fill_contact(&contact.fields, contact.submit).await
    }

    async fn fill_login(&self, cdp: &mut CdpClient, sign_in: &SignIn) -> Result<(), FillFailure> {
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
