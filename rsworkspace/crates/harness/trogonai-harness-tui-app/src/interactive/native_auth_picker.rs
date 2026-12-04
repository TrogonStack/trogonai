//! The credential picker's state in a native session.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_auth::{
    AuthRuntime, PickerRuntime, PickerView, PrepareError, PreparedLogin, SignInError, SourceInventory,
};
use trogonai_harness_host::{CancelToken, LaunchOutcome, UrlOpener};
use trogonai_harness_types::provider::ProviderId;

use trogonai_harness_cli::surface::provider_activation::ProviderLoginFailure;

mod constants;

use constants::{INVENTORY_CHANNEL_CAPACITY, LOGIN_EVENT_CHANNEL_CAPACITY};

/// Why a Gateway sign-in ended without a session.
#[derive(Debug)]
pub(super) enum GatewayFailure {
    Prepare(PrepareError),
    Sign(SignInError),
}

/// How a sign-in ended, by the kind of flow that ran.
#[derive(Debug)]
pub(super) enum LoginEnd {
    Gateway(Result<(), GatewayFailure>),
    Subscription(Result<(), ProviderLoginFailure>),
}

/// What a sign-in running on its own thread reports back.
#[derive(Debug)]
pub(super) enum LoginEvent {
    Prepared(PreparedLogin),
    Announced(String),
    Finished(LoginEnd),
}

/// Reports the authorization URL to the session, and opens it unless the
/// user asked for the browser to stay closed.
pub(super) struct AnnouncingOpener {
    inner: Arc<dyn UrlOpener>,
    open_browser: bool,
    events: SyncSender<LoginEvent>,
}

#[async_trait]
impl UrlOpener for AnnouncingOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        let _ = self.events.send(LoginEvent::Announced(target.to_owned()));
        if self.open_browser {
            self.inner.launch(target).await
        } else {
            LaunchOutcome::Opened
        }
    }
}

impl AnnouncingOpener {
    pub(super) fn new(inner: Arc<dyn UrlOpener>, open_browser: bool, events: SyncSender<LoginEvent>) -> Self {
        Self {
            inner,
            open_browser,
            events,
        }
    }
}

/// A sign-in running on its own thread while the picker shows where to go.
///
/// Dropping it cancels the work, so starting another sign-in replaces it.
#[derive(Debug)]
pub(super) struct PendingLogin {
    pub(super) provider: ProviderId,
    cancel: CancelToken,
    cancelled: AtomicBool,
    finished: AtomicBool,
    events: Receiver<LoginEvent>,
    backlog: Mutex<VecDeque<LoginEvent>>,
}

impl PendingLogin {
    pub(super) fn spawn(
        provider: ProviderId,
        work: impl FnOnce(&CancelToken, &SyncSender<LoginEvent>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let cancel = CancelToken::new();
        let (sender, events) = sync_channel(LOGIN_EVENT_CHANNEL_CAPACITY);
        let worker_cancel = cancel.clone();
        std::thread::Builder::new()
            .name("trogonai-sign-in".to_owned())
            .spawn(move || work(&worker_cancel, &sender))?;
        Ok(Self {
            provider,
            cancel,
            cancelled: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            events,
            backlog: Mutex::new(VecDeque::new()),
        })
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }

    pub(super) fn was_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub(super) fn is_gateway(&self) -> bool {
        self.provider == ProviderId::Gateway
    }

    /// Everything reported since the last call.
    pub(super) fn drain(&self) -> Vec<LoginEvent> {
        let mut events: Vec<LoginEvent> = self
            .backlog
            .lock()
            .map(|mut backlog| backlog.drain(..).collect())
            .unwrap_or_default();
        loop {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.finished.load(Ordering::SeqCst)
                        && !events.iter().any(|event| matches!(event, LoginEvent::Finished(_)))
                    {
                        events.push(LoginEvent::Finished(self.vanished_end()));
                    }
                    break;
                }
            }
        }
        if events.iter().any(|event| matches!(event, LoginEvent::Finished(_))) {
            self.finished.store(true, Ordering::SeqCst);
        }
        events
    }

    fn vanished_end(&self) -> LoginEnd {
        if self.is_gateway() {
            LoginEnd::Gateway(Err(GatewayFailure::Sign(SignInError::Cancelled)))
        } else {
            LoginEnd::Subscription(Err(ProviderLoginFailure::Failed))
        }
    }

    /// Blocks until the worker reports something, keeping it for the next
    /// [`Self::drain`]. A test waits on this instead of polling on a timer.
    #[cfg(test)]
    pub(super) fn await_event(&self) {
        if let Ok(event) = self.events.recv_timeout(std::time::Duration::from_secs(10))
            && let Ok(mut backlog) = self.backlog.lock()
        {
            backlog.push_back(event);
        }
    }
}

impl Drop for PendingLogin {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// A refresh of which credentials the machine holds, running off the input thread.
#[derive(Debug)]
pub(super) struct PendingInventory {
    outcome: Receiver<Result<SourceInventory, String>>,
    arrived: Mutex<Option<Result<SourceInventory, String>>>,
}

impl PendingInventory {
    pub(super) fn spawn(
        work: impl FnOnce() -> Result<SourceInventory, String> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (sender, outcome) = sync_channel(INVENTORY_CHANNEL_CAPACITY);
        std::thread::Builder::new()
            .name("trogonai-credential-inventory".to_owned())
            .spawn(move || {
                let _ = sender.send(work());
            })?;
        Ok(Self {
            outcome,
            arrived: Mutex::new(None),
        })
    }

    pub(super) fn take(&self) -> Option<Result<SourceInventory, String>> {
        if let Some(arrived) = self.arrived.lock().ok().and_then(|mut slot| slot.take()) {
            return Some(arrived);
        }
        match self.outcome.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the credential check stopped unexpectedly".to_owned())),
        }
    }

    #[cfg(test)]
    pub(super) fn await_outcome(&self) {
        if let Ok(outcome) = self.outcome.recv_timeout(std::time::Duration::from_secs(10))
            && let Ok(mut slot) = self.arrived.lock()
        {
            *slot = Some(outcome);
        }
    }
}

/// The credential session and the picker screen drawn over it.
#[derive(Debug, Default)]
pub(super) struct NativeAuthPicker {
    pub(super) auth: AuthRuntime,
    pub(super) picker: PickerRuntime,
    pub(super) login: Option<PendingLogin>,
    pub(super) inventory: Option<PendingInventory>,
}

impl NativeAuthPicker {
    pub(super) fn view(&self) -> PickerView<'_> {
        self.picker.view(&self.auth)
    }
}

#[cfg(test)]
mod tests;
