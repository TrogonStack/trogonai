//! Fake processors for tests and a single-process development run. They do
//! nothing real: no card is charged, no site is signed in to, no sandbox is
//! touched. Each records what it was asked, so a test can assert a processor
//! port was or was not called.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{
    CardExpiry, CardRejectionReason, IdempotencyKey, LastFour, LeaseId, Money, Origin, ProcessorChargeRef,
    ProcessorTokenRef, SecretRef, SecretVersion, SessionId, UseFailureReason, VariableName, Website,
};

use crate::plaintext::CaptureHandle;
use crate::ports::{
    CardCaptureProcessor, CardCheck, PaymentProcessor, PortError, Profile, SandboxBindingProcessor, TokenizedCard,
    TrustedFillProcessor,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Tokenizes, verifies and charges cards. By default every call succeeds.
#[derive(Clone)]
pub struct FakeCardProcessor {
    inner: Arc<CardInner>,
}

struct CardInner {
    tokenize_calls: AtomicUsize,
    verify_calls: AtomicUsize,
    charge_calls: AtomicUsize,
    forgotten: Mutex<Vec<String>>,
    keys: Mutex<Vec<String>>,
    tokenize_failure: Mutex<Option<PortError>>,
    verdict: Mutex<CardCheck>,
    charge_failure: Mutex<Option<UseFailureReason>>,
}

impl Default for FakeCardProcessor {
    fn default() -> Self {
        Self {
            inner: Arc::new(CardInner {
                tokenize_calls: AtomicUsize::new(0),
                verify_calls: AtomicUsize::new(0),
                charge_calls: AtomicUsize::new(0),
                forgotten: Mutex::default(),
                keys: Mutex::default(),
                tokenize_failure: Mutex::default(),
                verdict: Mutex::new(CardCheck::Verified),
                charge_failure: Mutex::default(),
            }),
        }
    }
}

impl FakeCardProcessor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_tokenize(&self, error: Option<PortError>) {
        *lock(&self.inner.tokenize_failure) = error;
    }

    pub fn reject_cards(&self, reason: CardRejectionReason) {
        *lock(&self.inner.verdict) = CardCheck::Rejected(reason);
    }

    pub fn fail_charges(&self, reason: Option<UseFailureReason>) {
        *lock(&self.inner.charge_failure) = reason;
    }

    pub fn tokenize_calls(&self) -> usize {
        self.inner.tokenize_calls.load(Ordering::SeqCst)
    }

    pub fn verify_calls(&self) -> usize {
        self.inner.verify_calls.load(Ordering::SeqCst)
    }

    pub fn charge_calls(&self) -> usize {
        self.inner.charge_calls.load(Ordering::SeqCst)
    }

    pub fn forgotten(&self) -> Vec<String> {
        lock(&self.inner.forgotten).clone()
    }

    /// The idempotency key of every outward call, in call order.
    pub fn keys(&self) -> Vec<String> {
        lock(&self.inner.keys).clone()
    }
}

impl CardCaptureProcessor for FakeCardProcessor {
    fn tokenize<'a>(
        &'a self,
        handle: &'a CaptureHandle,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<TokenizedCard, PortError>> {
        async move {
            lock(&self.inner.keys).push(key.as_str().to_owned());
            self.inner.tokenize_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = lock(&self.inner.tokenize_failure).clone() {
                return Err(error);
            }
            let rejected = |error: &dyn std::fmt::Display| PortError::Rejected(error.to_string());
            Ok(TokenizedCard {
                token_ref: ProcessorTokenRef::parse(format!("tok_{}", handle.as_str())).map_err(|e| rejected(&e))?,
                last_four: LastFour::parse("4242").map_err(|e| rejected(&e))?,
                expiry: CardExpiry::new(12, 2099).map_err(|e| rejected(&e))?,
            })
        }
        .boxed()
    }
}

impl PaymentProcessor for FakeCardProcessor {
    fn verify<'a>(
        &'a self,
        _token: &'a ProcessorTokenRef,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<CardCheck, PortError>> {
        async move {
            lock(&self.inner.keys).push(key.as_str().to_owned());
            self.inner.verify_calls.fetch_add(1, Ordering::SeqCst);
            Ok(*lock(&self.inner.verdict))
        }
        .boxed()
    }

    fn charge<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        _amount: &'a Money,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<ProcessorChargeRef, UseFailureReason>> {
        async move {
            lock(&self.inner.keys).push(key.as_str().to_owned());
            self.inner.charge_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(reason) = *lock(&self.inner.charge_failure) {
                return Err(reason);
            }
            ProcessorChargeRef::parse(format!("ch_{}", token.as_str()))
                .map_err(|_| UseFailureReason::ProcessorUnavailable)
        }
        .boxed()
    }

    fn forget<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            lock(&self.inner.keys).push(key.as_str().to_owned());
            lock(&self.inner.forgotten).push(token.as_str().to_owned());
            Ok(())
        }
        .boxed()
    }
}

/// Signs in and fills contacts. By default every call succeeds.
#[derive(Clone, Default)]
pub struct FakeTrustedFill {
    inner: Arc<FillInner>,
}

#[derive(Default)]
struct FillInner {
    sign_in_calls: AtomicUsize,
    fill_calls: AtomicUsize,
    fill_origins: Mutex<Vec<String>>,
    fill_submits: Mutex<Vec<bool>>,
    failure: Mutex<Option<UseFailureReason>>,
}

impl FakeTrustedFill {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_with(&self, reason: Option<UseFailureReason>) {
        *lock(&self.inner.failure) = reason;
    }

    pub fn sign_in_calls(&self) -> usize {
        self.inner.sign_in_calls.load(Ordering::SeqCst)
    }

    pub fn fill_calls(&self) -> usize {
        self.inner.fill_calls.load(Ordering::SeqCst)
    }

    /// The allowed origin of every contact fill, in call order.
    pub fn fill_origins(&self) -> Vec<String> {
        lock(&self.inner.fill_origins).clone()
    }

    /// Whether each contact fill was asked to submit, in call order.
    pub fn fill_submits(&self) -> Vec<bool> {
        lock(&self.inner.fill_submits).clone()
    }
}

impl TrustedFillProcessor for FakeTrustedFill {
    fn sign_in<'a>(
        &'a self,
        _secret_ref: &'a SecretRef,
        _secret_version: SecretVersion,
        _profile: &'a Profile,
        _website: &'a Website,
        _session_id: &'a SessionId,
        _key: &'a IdempotencyKey,
        _allowed_origin: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>> {
        async move {
            self.inner.sign_in_calls.fetch_add(1, Ordering::SeqCst);
            lock(&self.inner.failure).map_or(Ok(()), Err)
        }
        .boxed()
    }

    fn fill_contact<'a>(
        &'a self,
        _profile: &'a Profile,
        allowed_origin: &'a Origin,
        submit: bool,
        _session_id: &'a SessionId,
        _key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>> {
        async move {
            self.inner.fill_calls.fetch_add(1, Ordering::SeqCst);
            lock(&self.inner.fill_origins).push(allowed_origin.as_str().to_owned());
            lock(&self.inner.fill_submits).push(submit);
            lock(&self.inner.failure).map_or(Ok(()), Err)
        }
        .boxed()
    }
}

/// Binds secrets into sandbox leases. By default every call succeeds.
#[derive(Clone, Default)]
pub struct FakeSandboxBinding {
    inner: Arc<BindInner>,
}

#[derive(Default)]
struct BindInner {
    calls: AtomicUsize,
    keys: Mutex<Vec<String>>,
    versions: Mutex<Vec<u32>>,
    failure: Mutex<Option<UseFailureReason>>,
}

impl FakeSandboxBinding {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_with(&self, reason: Option<UseFailureReason>) {
        *lock(&self.inner.failure) = reason;
    }

    pub fn calls(&self) -> usize {
        self.inner.calls.load(Ordering::SeqCst)
    }

    /// The secret version of every bind, in call order.
    pub fn versions(&self) -> Vec<u32> {
        lock(&self.inner.versions).clone()
    }

    /// The idempotency key of every bind, in call order.
    pub fn keys(&self) -> Vec<String> {
        lock(&self.inner.keys).clone()
    }
}

impl SandboxBindingProcessor for FakeSandboxBinding {
    fn bind<'a>(
        &'a self,
        _secret_ref: &'a SecretRef,
        secret_version: SecretVersion,
        variable_name: &'a VariableName,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<LeaseId, UseFailureReason>> {
        async move {
            lock(&self.inner.keys).push(key.as_str().to_owned());
            lock(&self.inner.versions).push(secret_version.get());
            let call = self.inner.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(reason) = *lock(&self.inner.failure) {
                return Err(reason);
            }
            LeaseId::parse(format!(
                "lease_{}_{}_{call}",
                session_id.as_str(),
                variable_name.as_str()
            ))
            .map_err(|_| UseFailureReason::LeaseUnavailable)
        }
        .boxed()
    }
}

/// The fakes together, with a handle to each for assertions.
#[derive(Clone, Default)]
pub struct FakeProcessors {
    pub cards: FakeCardProcessor,
    pub trusted_fill: FakeTrustedFill,
    pub sandbox: FakeSandboxBinding,
}

impl FakeProcessors {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn processors(&self) -> crate::processors::Processors {
        crate::processors::Processors {
            card_capture: Arc::new(self.cards.clone()),
            payments: Arc::new(self.cards.clone()),
            trusted_fill: Arc::new(self.trusted_fill.clone()),
            sandbox: Arc::new(self.sandbox.clone()),
        }
    }
}
