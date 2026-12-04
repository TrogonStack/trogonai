//! The half of a change subscription that keeps a connection open and feeds the
//! other half.

use std::cell::{Ref, RefCell, RefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;
use trogonai_harness_host::{Clock, HttpTransport, Timer};

use crate::contract::NotificationSink;
use crate::elicitation::{Limits, classify_legacy_url_completion_notification};
use crate::feature_cache::{
    CoalesceDecision, NotificationDecision, NotificationKind, Protocol, SubscriptionExpectation, classify_notification,
    decide_coalesce, retry_delay_ms,
};
use crate::legacy_streamable_http::{Client as LegacyClient, Control as LegacyControl, LegacyError};
use crate::operation_control::CancellationSources;
use crate::stdio::{Deadline, Readiness, RequestError, RequestPurpose, RequestReadiness, elapsed_millis};
use crate::stdio_dispatcher::{Dispatcher, DispatcherSeams, RequestControl, RequestOptions, Routes};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{
    FeatureInvalidation, Filters, FinishReason, InvalidSubscriptionResponseError, NOTIFICATION_FRAME_LIMIT,
    NotificationSource, ReaderStatus, SubscriptionState, Transport, build_listen_request, parse_notification,
    validate_listen_response,
};

mod constants;
use constants::{LISTENER_LIFETIME, LISTENER_LIFETIME_MS, STOP_POLL};

/// Somewhere to hand a notification that this subscription is not the one that
/// acts on it.
///
/// A legacy connection carries elicitation completions on the same stream as
/// its change notifications, and those belong to whoever asked the question
/// rather than to the cache this subscription feeds.
pub trait PassthroughSink {
    /// Takes one notification that arrived on `source`.
    fn deliver(&self, source: NotificationSource<'_>, notification: &Value);
}

/// Where passed-through notifications go, and what they are labelled with.
#[derive(Clone, Copy)]
pub struct Passthrough<'call> {
    /// The connection every notification passed through here arrived on.
    pub source: NotificationSource<'call>,
    /// Who takes them.
    pub sink: &'call dyn PassthroughSink,
}

impl std::fmt::Debug for Passthrough<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Passthrough")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// What one HTTP listen attempt is asked to carry out.
#[derive(Clone, Copy)]
pub struct HttpListen<'call> {
    /// The server the listen request goes to.
    pub server_name: &'call str,
    /// The connection generation it belongs to.
    pub connection_generation: u64,
    /// The `subscriptions/listen` request to send.
    pub request_body: &'call str,
    /// Where notifications arriving on the attempt go.
    pub notifications: &'call dyn NotificationSink,
    /// When the attempt is abandoned.
    pub deadline: Deadline,
    /// The flag that says the attempt has been given up on.
    pub cancel_flag: &'call AtomicBool,
}

impl std::fmt::Debug for HttpListen<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpListen")
            .field("server_name", &self.server_name)
            .field("connection_generation", &self.connection_generation)
            .finish_non_exhaustive()
    }
}

/// Why an HTTP listen attempt ended without an answer.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ListenerRefusalError {
    /// The server does not offer a notification listener at all.
    #[error("the server does not carry a notification listener")]
    ListenerUnsupported,
    /// The server wants credentials the runtime does not have.
    #[error("the server asked for credentials")]
    AuthenticationRequired,
    /// The session the subscription belonged to is gone.
    #[error("the session the subscription belonged to has expired")]
    SessionExpired,
    /// The stream ended without ever answering the listen request.
    #[error("the listen ended without a final response")]
    MissingFinalResponse,
    /// The attempt was given up on.
    #[error("the listen was given up on")]
    Cancelled,
    /// Anything else, which is worth another attempt.
    #[error("the listen could not be carried out: {reason}")]
    Refused {
        /// What the transport refused it with.
        reason: String,
    },
}

/// The name this error type had before error types carried the `Error` suffix.
pub type ListenerRefusal = ListenerRefusalError;

/// Sends one `subscriptions/listen` request over HTTP and reads it to its end.
///
/// The futures are not `Send`: a subscription and everything that feeds it run
/// on one task, and the sink handed in borrows state that never leaves it.
#[async_trait(?Send)]
pub trait HttpListener {
    /// Carries out one listen attempt and returns the body that ended it.
    ///
    /// # Errors
    ///
    /// [`ListenerRefusalError`] for why the attempt ended without one.
    async fn listen(&self, listen: HttpListen<'_>) -> Result<String, ListenerRefusalError>;
}

/// Which live connection a listener is driving.
pub enum Channel<'call> {
    /// A child process on the legacy protocol, whose notifications arrive on
    /// the dispatcher's own pump rather than on a listen request.
    LegacyStdio,
    /// Streamable HTTP on the legacy protocol.
    LegacyHttp {
        /// The client holding the session.
        client: &'call LegacyClient,
        /// What it sends over.
        http: &'call dyn HttpTransport,
    },
    /// The legacy server-sent-events transport, whose reader is its own.
    LegacySse(&'call dyn ReaderStatus),
    /// A child process on the modern protocol.
    ModernStdio(&'call mut Dispatcher),
    /// Streamable HTTP on the modern protocol.
    ModernHttp {
        /// The server the listen request names.
        server_name: &'call str,
        /// Who carries the listen out.
        listener: &'call dyn HttpListener,
    },
}

impl<'call> Channel<'call> {
    /// Which protocol's rules the notifications on it are read under.
    const fn protocol(&self) -> Protocol {
        match self {
            Self::LegacyStdio | Self::LegacyHttp { .. } | Self::LegacySse(_) => Protocol::Legacy,
            Self::ModernStdio(_) | Self::ModernHttp { .. } => Protocol::Modern,
        }
    }

    /// How the subscription state describes it.
    const fn transport(&self) -> Transport<'call> {
        match self {
            Self::LegacyStdio => Transport::LegacyStdio,
            Self::LegacyHttp { .. } => Transport::LegacyHttp,
            Self::LegacySse(reader) => Transport::LegacySse(*reader),
            Self::ModernStdio(_) => Transport::ModernStdio,
            Self::ModernHttp { .. } => Transport::ModernHttp,
        }
    }
}

impl std::fmt::Debug for Channel<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::LegacyStdio => "LegacyStdio",
            Self::LegacyHttp { .. } => "LegacyHttp",
            Self::LegacySse(_) => "LegacySse",
            Self::ModernStdio(_) => "ModernStdio",
            Self::ModernHttp { .. } => "ModernHttp",
        })
    }
}

/// The host capabilities a listener needs.
#[derive(Clone, Copy)]
pub struct ListenerSeams<'call> {
    /// Reads the time the deadlines are measured against.
    pub clock: &'call dyn Clock,
    /// Waits between attempts and between deadline checks.
    pub timer: &'call dyn Timer,
}

impl std::fmt::Debug for ListenerSeams<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ListenerSeams").finish_non_exhaustive()
    }
}

/// Why a listen attempt ended without an answer.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ListenError {
    /// A child process refused it.
    #[error(transparent)]
    Stdio(#[from] RequestError),
    /// A legacy HTTP connection refused it.
    #[error(transparent)]
    Legacy(#[from] LegacyError),
    /// The HTTP listener seam refused it.
    #[error(transparent)]
    Http(#[from] ListenerRefusalError),
    /// The server answered, but not the request that was sent.
    #[error(transparent)]
    Response(#[from] InvalidSubscriptionResponseError),
    /// A modern stdio subscription was opened with nothing to wait on.
    ///
    /// The caller of a modern stdio subscription blocks until the listen
    /// request commits, so it has to say how long it is prepared to wait.
    #[error("a modern stdio subscription needs a startup deadline")]
    StartupDeadlineMissing,
}

impl ListenError {
    /// Whether it means the attempt was given up on rather than that it failed.
    const fn is_cancellation(&self) -> bool {
        matches!(
            self,
            Self::Stdio(RequestError::Cancelled | RequestError::RequestCancelled)
                | Self::Legacy(LegacyError::Cancelled)
                | Self::Http(ListenerRefusalError::Cancelled)
        )
    }

    /// Why the subscription is over, or `None` when another attempt is worth
    /// making.
    const fn terminal_reason(&self) -> Option<FinishReason> {
        match self {
            Self::Legacy(LegacyError::McpNotificationListenerUnsupported)
            | Self::Http(ListenerRefusalError::ListenerUnsupported) => Some(FinishReason::Unsupported),
            Self::Legacy(LegacyError::McpAuthenticationRequired { .. })
            | Self::Http(ListenerRefusalError::AuthenticationRequired) => Some(FinishReason::AuthenticationRequired),
            Self::Legacy(LegacyError::McpSessionExpired) | Self::Http(ListenerRefusalError::SessionExpired) => {
                Some(FinishReason::SessionExpired)
            }
            Self::Legacy(LegacyError::MissingFinalResponse)
            | Self::Http(ListenerRefusalError::MissingFinalResponse) => Some(FinishReason::Closed),
            _ => None,
        }
    }

    /// The refusal to record against a startup handshake, when there is one.
    ///
    /// Only a modern stdio subscription is waited on that way, so a refusal
    /// from any other transport has nobody to report it to.
    const fn startup_failure(&self) -> Option<RequestError> {
        match self {
            Self::Stdio(error) => Some(*error),
            _ => None,
        }
    }
}

/// What the opener of a modern stdio subscription is waiting on.
#[derive(Clone, Copy, Debug)]
struct Startup<'call> {
    readiness: RequestReadiness,
    deadline: Option<Deadline>,
    cancel_flag: Option<&'call AtomicBool>,
}

/// Everything one listen attempt needs that is not the connection itself.
#[derive(Clone, Copy)]
struct Attempt<'call, 'listener> {
    seams: ListenerSeams<'listener>,
    notifications: &'listener dyn NotificationSink,
    cancel: &'listener AtomicBool,
    filters: Filters<'call>,
    request_id: u64,
    app_version: &'listener str,
}

/// The notification sink a subscription's frames are delivered to.
pub struct SubscriptionNotifications<'listener, 'call> {
    state: &'listener RefCell<SubscriptionState<'call>>,
    cancel: &'listener AtomicBool,
    passthrough: Option<&'listener Passthrough<'call>>,
    filters: Filters<'call>,
    connection_generation: u64,
    protocol: Protocol,
}

impl std::fmt::Debug for SubscriptionNotifications<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubscriptionNotifications")
            .field("connection_generation", &self.connection_generation)
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

impl NotificationSink for SubscriptionNotifications<'_, '_> {
    fn notify(&self, notification: &Value) {
        if self.filters.elicitation_complete
            && classify_legacy_url_completion_notification(notification, &Limits::default()).is_some()
        {
            if let Some(passthrough) = self.passthrough {
                passthrough.sink.deliver(passthrough.source, notification);
            }
            return;
        }
        let Some(parsed) = parse_notification(notification, &self.filters) else {
            return;
        };
        let mut state = self.state.borrow_mut();
        let identity = state.identity();
        let decision = classify_notification(
            &SubscriptionExpectation {
                protocol: self.protocol,
                capability_advertised: true,
                connection_generation: self.connection_generation,
                event_connection_generation: self.connection_generation,
                subscription: match self.protocol {
                    Protocol::Modern => Some(identity),
                    Protocol::Legacy => None,
                },
                acknowledged: state.is_acknowledged(),
            },
            &parsed,
        );
        match decision {
            NotificationDecision::Acknowledge => state.acknowledge(),
            NotificationDecision::Invalidate => {
                let coalesce = decide_coalesce(invalidation_pending(&state, parsed.kind), decision);
                match parsed.kind {
                    NotificationKind::ToolsListChanged => {
                        state.raise_invalidation(FeatureInvalidation::Tools);
                    }
                    NotificationKind::ResourcesListChanged => {
                        state.raise_invalidation(FeatureInvalidation::Resources);
                    }
                    NotificationKind::ResourceUpdated => {
                        state.raise_resource_update();
                    }
                    NotificationKind::PromptsListChanged => {
                        state.raise_invalidation(FeatureInvalidation::Prompts);
                    }
                    _ => return,
                }
                state.record_notification(matches!(coalesce, CoalesceDecision::AlreadyPending));
            }
            NotificationDecision::CloseSubscription => {
                state.request_stop();
                self.cancel.store(true, Ordering::Release);
            }
            NotificationDecision::CloseUnsupported => {
                state.mark_unsupported();
                state.request_stop();
                self.cancel.store(true, Ordering::Release);
            }
            NotificationDecision::IgnoreUnadvertised
            | NotificationDecision::IgnoreMalformed
            | NotificationDecision::IgnoreDuplicate
            | NotificationDecision::IgnoreLateGeneration
            | NotificationDecision::IgnoreUnrelated => {}
        }
    }
}

/// Whether an invalidation of what `kind` names is already outstanding.
fn invalidation_pending(state: &SubscriptionState<'_>, kind: NotificationKind) -> bool {
    match kind {
        NotificationKind::ToolsListChanged => state.has_invalidation(),
        NotificationKind::ResourcesListChanged => state.has_invalidation_for(FeatureInvalidation::Resources),
        NotificationKind::ResourceUpdated => state.has_resource_update(),
        NotificationKind::PromptsListChanged => state.has_invalidation_for(FeatureInvalidation::Prompts),
        _ => false,
    }
}

/// One server's change subscription, and the connection it is held open on.
///
/// The bookkeeping half is [`SubscriptionState`], which this owns: notifications arriving
/// during a listen write it, and the caller reads it between drives.
#[derive(Debug)]
pub struct Listener<'call> {
    channel: Channel<'call>,
    state: RefCell<SubscriptionState<'call>>,
    cancel: AtomicBool,
    filters: Filters<'call>,
    passthrough: Option<Passthrough<'call>>,
    startup: Startup<'call>,
    connection_generation: u64,
    app_version: &'call str,
}

impl<'call> Listener<'call> {
    /// A subscription on a child process.
    ///
    /// # Errors
    ///
    /// [`ListenError::StartupDeadlineMissing`] when a modern subscription is
    /// opened with nothing for its opener to wait on.
    pub fn for_stdio(opening: StdioOpening<'call>) -> Result<Self, ListenError> {
        let StdioOpening {
            dispatcher,
            protocol,
            connection_generation,
            request_id,
            subscription_generation,
            filters,
            startup_deadline,
            startup_cancel_flag,
            app_version,
        } = opening;
        if protocol == Protocol::Modern && startup_deadline.is_none() {
            return Err(ListenError::StartupDeadlineMissing);
        }
        Ok(Self::over(
            match protocol {
                Protocol::Modern => Channel::ModernStdio(dispatcher),
                Protocol::Legacy => Channel::LegacyStdio,
            },
            connection_generation,
            request_id,
            subscription_generation,
            filters,
            app_version,
            Startup {
                readiness: RequestReadiness::new(),
                deadline: startup_deadline,
                cancel_flag: startup_cancel_flag,
            },
        ))
    }

    /// A legacy subscription on a child process, whose notifications also carry
    /// somebody else's elicitation completions.
    #[must_use]
    pub fn for_legacy_stdio_with_notifications(
        connection_generation: u64,
        subscription_generation: u64,
        filters: Filters<'call>,
        app_version: &'call str,
        passthrough: Passthrough<'call>,
    ) -> Self {
        let mut listener = Self::over(
            Channel::LegacyStdio,
            connection_generation,
            0,
            subscription_generation,
            filters,
            app_version,
            Startup {
                readiness: RequestReadiness::new(),
                deadline: None,
                cancel_flag: None,
            },
        );
        listener.passthrough = Some(passthrough);
        listener
    }

    /// A modern subscription carried over HTTP.
    #[must_use]
    pub fn for_http(
        server_name: &'call str,
        listener: &'call dyn HttpListener,
        connection_generation: u64,
        request_id: u64,
        subscription_generation: u64,
        filters: Filters<'call>,
        app_version: &'call str,
    ) -> Self {
        Self::over(
            Channel::ModernHttp { server_name, listener },
            connection_generation,
            request_id,
            subscription_generation,
            filters,
            app_version,
            Startup {
                readiness: RequestReadiness::new(),
                deadline: None,
                cancel_flag: None,
            },
        )
    }

    /// A legacy subscription carried over server-sent events.
    #[must_use]
    pub fn for_legacy_sse(
        reader: &'call dyn ReaderStatus,
        connection_generation: u64,
        subscription_generation: u64,
        filters: Filters<'call>,
        app_version: &'call str,
    ) -> Self {
        Self::over(
            Channel::LegacySse(reader),
            connection_generation,
            0,
            subscription_generation,
            filters,
            app_version,
            Startup {
                readiness: RequestReadiness::new(),
                deadline: None,
                cancel_flag: None,
            },
        )
    }

    fn over(
        channel: Channel<'call>,
        connection_generation: u64,
        request_id: u64,
        subscription_generation: u64,
        filters: Filters<'call>,
        app_version: &'call str,
        startup: Startup<'call>,
    ) -> Self {
        let mut state = SubscriptionState::new(
            channel.transport(),
            connection_generation,
            filters
                .resource_subscriptions
                .iter()
                .map(|uri| (*uri).to_owned())
                .collect(),
        );
        state.set_identity(request_id, subscription_generation);
        Self {
            channel,
            state: RefCell::new(state),
            cancel: AtomicBool::new(false),
            filters,
            passthrough: None,
            startup,
            connection_generation,
            app_version,
        }
    }

    /// What this subscription knows, for reading.
    #[must_use]
    pub fn state(&self) -> Ref<'_, SubscriptionState<'call>> {
        self.state.borrow()
    }

    /// What this subscription knows, for the caller that publishes against it.
    pub fn state_mut(&mut self) -> RefMut<'_, SubscriptionState<'call>> {
        self.state.borrow_mut()
    }

    /// What this subscription asked to be told about.
    #[must_use]
    pub const fn filters(&self) -> Filters<'call> {
        self.filters
    }

    /// How far the opening listen request has got.
    #[must_use]
    pub const fn startup_state(&self) -> Readiness {
        self.startup.readiness.current()
    }

    /// The sink the transport's own reader delivers notifications to.
    ///
    /// A legacy subscription has no listen request of its own, so its frames
    /// arrive on whatever the transport is already reading, and this is what
    /// that reader hands them to.
    #[must_use]
    pub fn notifications(&self) -> SubscriptionNotifications<'_, 'call> {
        SubscriptionNotifications {
            state: &self.state,
            cancel: &self.cancel,
            passthrough: self.passthrough.as_ref(),
            filters: self.filters,
            connection_generation: self.connection_generation,
            protocol: self.channel.protocol(),
        }
    }

    /// Asks the listener to stop at its next opportunity.
    pub fn request_stop(&self) {
        self.cancel.store(true, Ordering::Release);
        self.state.borrow_mut().request_stop();
    }

    /// Stops the listener and gives it up.
    pub fn stop(self) {
        self.request_stop();
    }

    /// Holds the subscription open until it ends, and records why.
    pub async fn run(&mut self, seams: ListenerSeams<'_>) {
        let reason = self.listen_until_finished(seams).await;
        self.startup.readiness.mark_stopped();
        self.state.borrow_mut().finish(reason);
    }

    async fn listen_until_finished(&mut self, seams: ListenerSeams<'_>) -> FinishReason {
        let Self {
            channel,
            state,
            cancel,
            filters,
            passthrough,
            startup,
            connection_generation,
            app_version,
        } = self;
        let protocol = channel.protocol();
        let mut retry_attempt: u8 = 0;
        let mut first_attempt = true;
        while !cancel.load(Ordering::Acquire) {
            if !first_attempt {
                let delay = Duration::from_millis(retry_delay_ms(retry_attempt));
                if !wait_for_retry(seams, cancel, delay).await {
                    return FinishReason::Running;
                }
                retry_attempt = retry_attempt.saturating_add(1);
                {
                    let mut state = state.borrow_mut();
                    let identity = state.identity();
                    state.set_identity(identity.request_id, identity.generation.saturating_add(1));
                }
                if let Channel::ModernStdio(dispatcher) = &mut *channel {
                    let Ok(request_id) = dispatcher.reserve_request_id() else {
                        continue;
                    };
                    let mut state = state.borrow_mut();
                    let generation = state.identity().generation;
                    state.set_identity(request_id, generation);
                }
            }
            first_attempt = false;
            state.borrow_mut().clear_acknowledgement();

            let notifications = SubscriptionNotifications {
                state,
                cancel,
                passthrough: passthrough.as_ref(),
                filters: *filters,
                connection_generation: *connection_generation,
                protocol,
            };
            let attempt = Attempt {
                seams,
                notifications: &notifications,
                cancel,
                filters: *filters,
                request_id: state.borrow().identity().request_id,
                app_version,
            };
            let outcome = match &mut *channel {
                Channel::LegacyStdio | Channel::LegacySse(_) => return FinishReason::Running,
                Channel::ModernStdio(dispatcher) => listen_stdio(attempt, dispatcher, startup).await,
                Channel::ModernHttp { server_name, listener } => {
                    listen_http(attempt, server_name, *listener, *connection_generation).await
                }
                Channel::LegacyHttp { client, http } => listen_legacy_http(attempt, client, *http).await,
            };

            if let Err(error) = outcome {
                if let Some(failure) = error.startup_failure() {
                    startup.readiness.mark_failed(failure);
                }
                if cancel.load(Ordering::Acquire) || error.is_cancellation() {
                    return if state.borrow().is_unsupported() {
                        FinishReason::Unsupported
                    } else {
                        FinishReason::Cancelled
                    };
                }
                if let Some(reason) = error.terminal_reason() {
                    return reason;
                }
                continue;
            }
            return FinishReason::Closed;
        }
        FinishReason::Running
    }
}

/// Opens one listen request on a child process and reads it to its end.
async fn listen_stdio(
    attempt: Attempt<'_, '_>,
    dispatcher: &mut Dispatcher,
    startup: &mut Startup<'_>,
) -> Result<(), ListenError> {
    let body = build_listen_request(attempt.request_id, &attempt.filters, attempt.app_version);
    let startup_pending = matches!(startup.readiness.current(), Readiness::Spawned | Readiness::Registered);
    let mut options = RequestOptions::new(attempt.request_id, &body, NOTIFICATION_FRAME_LIMIT);
    options.timeout = LISTENER_LIFETIME;
    options.purpose = RequestPurpose::Subscription;
    options.control = RequestControl {
        cancel_flag: Some(attempt.cancel),
        commit_deadline: if startup_pending { startup.deadline } else { None },
        commit_cancel_flag: if startup_pending { startup.cancel_flag } else { None },
        ..RequestControl::default()
    };
    options.routes = Routes {
        notifications: Some(attempt.notifications),
        ..Routes::default()
    };
    if startup_pending {
        options.readiness = Some(&mut startup.readiness);
    }
    let response = dispatcher
        .request(
            DispatcherSeams {
                clock: attempt.seams.clock,
                timer: attempt.seams.timer,
            },
            options,
        )
        .await?;
    validate_listen_response(&response, attempt.request_id)?;
    Ok(())
}

/// Opens one listen request over HTTP and reads it to its end.
async fn listen_http(
    attempt: Attempt<'_, '_>,
    server_name: &str,
    listener: &dyn HttpListener,
    connection_generation: u64,
) -> Result<(), ListenError> {
    let body = build_listen_request(attempt.request_id, &attempt.filters, attempt.app_version);
    let response = listener
        .listen(HttpListen {
            server_name,
            connection_generation,
            request_body: &body,
            notifications: attempt.notifications,
            deadline: Deadline::after(attempt.seams.clock, LISTENER_LIFETIME),
            cancel_flag: attempt.cancel,
        })
        .await?;
    validate_listen_response(&response, attempt.request_id)?;
    Ok(())
}

/// Reads a legacy streamable-HTTP connection's notification stream to its end.
///
/// There is no listen request on this protocol: the stream is opened by asking
/// for it, and every notification on it belongs to whoever is subscribed.
async fn listen_legacy_http(
    attempt: Attempt<'_, '_>,
    client: &LegacyClient,
    http: &dyn HttpTransport,
) -> Result<(), ListenError> {
    let control = LegacyControl {
        deadline_ms: elapsed_millis(attempt.seams.clock).saturating_add(i64::from(LISTENER_LIFETIME_MS)),
        deadline_gate: None,
        cancellation: CancellationSources {
            caller: Some(attempt.cancel),
            runtime: None,
        },
    };
    client
        .listen_notifications(
            PostSeams {
                http,
                clock: attempt.seams.clock,
                timer: attempt.seams.timer,
            },
            NOTIFICATION_FRAME_LIMIT,
            attempt.notifications,
            control,
        )
        .await?;
    Ok(())
}

/// Waits `delay` before the next attempt, giving up early if asked to.
///
/// Nothing else runs here while this waits, so the poll is what makes the wait interruptible by
/// whoever is driving the listener alongside it.
async fn wait_for_retry(seams: ListenerSeams<'_>, cancel: &AtomicBool, delay: Duration) -> bool {
    let mut elapsed = Duration::ZERO;
    while elapsed < delay {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let step = STOP_POLL.min(delay - elapsed);
        seams.timer.sleep(step).await;
        elapsed = elapsed.saturating_add(step);
    }
    !cancel.load(Ordering::Acquire)
}

/// What opening a subscription on a child process needs to know.
#[derive(Debug)]
pub struct StdioOpening<'call> {
    /// The connection the listen request goes out on.
    pub dispatcher: &'call mut Dispatcher,
    /// Which protocol's rules the subscription runs under.
    pub protocol: Protocol,
    /// The connection generation it belongs to.
    pub connection_generation: u64,
    /// The request id the listen request claims.
    pub request_id: u64,
    /// Which attempt at this subscription it is.
    pub subscription_generation: u64,
    /// What it asks to be told about.
    pub filters: Filters<'call>,
    /// How long the opener will wait for the request to commit.
    pub startup_deadline: Option<Deadline>,
    /// The opener's give-up flag.
    pub startup_cancel_flag: Option<&'call AtomicBool>,
    /// The version the runtime reports itself as.
    pub app_version: &'call str,
}

#[cfg(test)]
mod tests;
