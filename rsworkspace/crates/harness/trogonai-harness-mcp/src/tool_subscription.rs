//! What a connection asks a server to tell it about, and what it makes of what
//! the server then says.
//!
//! Everything is decided from the frame and the filters that were asked for, so
//! a notification for a filter nobody opened is read as nothing in particular
//! rather than acted on, and an acknowledgement that quietly widens the grant is
//! refused rather than accepted. The check fails closed on both sides: a grant
//! missing a filter and a grant adding one are equally not the subscription that
//! was asked for.
//!
//! The half that holds a connection open and feeds all this is
//! [`crate::subscription_listener`], because its shape follows from the
//! transport rather than from anything decided here.

use serde_json::{Map, Value};
use thiserror::Error;

use crate::feature_cache::{Notification, NotificationKind};
use crate::protocol_negotiation::MODERN_PROTOCOL_VERSION;

mod constants;
pub use constants::NOTIFICATION_FRAME_LIMIT;
use constants::SUBSCRIPTION_ID_KEY;

/// What a connection asked to be told about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filters<'filters> {
    /// Tell me when the tool list changes.
    pub tools_list_changed: bool,
    /// Tell me when the resource list changes.
    pub resources_list_changed: bool,
    /// Tell me when the prompt list changes.
    pub prompts_list_changed: bool,
    /// Tell me when an elicitation finishes.
    pub elicitation_complete: bool,
    /// Tell me when one of these resources changes.
    pub resource_subscriptions: &'filters [&'filters str],
}

impl Filters<'_> {
    /// Whether anything at all was asked for.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.tools_list_changed
            || self.resources_list_changed
            || self.prompts_list_changed
            || self.elicitation_complete
            || !self.resource_subscriptions.is_empty()
    }
}

/// Which connection a notification came in on.
///
/// Carried alongside every passed-through notification because a frame is only
/// meaningful against the connection that was live when it arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NotificationSource<'source> {
    /// The server that sent it.
    pub server_name: &'source str,
    /// The connection generation it arrived on.
    pub connection_generation: u64,
    /// The client generation it arrived on.
    pub client_generation: u64,
    /// The auth generation it arrived on.
    pub auth_generation: u64,
}

/// Which cache a notification invalidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeatureInvalidation {
    /// The tool list.
    Tools,
    /// The resource list.
    Resources,
    /// One resource's contents.
    ResourceRead,
    /// The resource template list.
    ResourceTemplates,
    /// The prompt list.
    Prompts,
}

/// A subscription response that does not answer the request that was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the subscription response does not answer the listen request")]
pub struct InvalidSubscriptionResponseError;

/// Reads one notification frame against the filters that were opened.
///
/// Returns `None` for anything that is not a well-formed JSON-RPC notification,
/// and [`NotificationKind::Other`] for a well-formed one that no open filter
/// asked for, so an unrequested notification is never mistaken for an event
/// somebody is waiting on.
#[must_use]
pub fn parse_notification<'frame>(value: &'frame Value, filters: &Filters<'_>) -> Option<Notification<'frame>> {
    let object = value.as_object()?;
    if object.get("jsonrpc").and_then(Value::as_str)? != "2.0" {
        return None;
    }
    let method = object.get("method").and_then(Value::as_str)?;
    let filtered = |asked: bool, kind: NotificationKind| Notification {
        kind: if asked { kind } else { NotificationKind::Other },
        subscription_id: subscription_id(object),
        ..Notification::default()
    };
    match method {
        "notifications/subscriptions/acknowledged" => Some(Notification {
            kind: if acknowledgement_accepts_filters(object, filters) {
                NotificationKind::SubscriptionAcknowledged
            } else {
                NotificationKind::SubscriptionFilterUnsupported
            },
            subscription_id: subscription_id(object),
            ..Notification::default()
        }),
        "notifications/tools/list_changed" => {
            Some(filtered(filters.tools_list_changed, NotificationKind::ToolsListChanged))
        }
        "notifications/resources/list_changed" => Some(filtered(
            filters.resources_list_changed,
            NotificationKind::ResourcesListChanged,
        )),
        "notifications/prompts/list_changed" => Some(filtered(
            filters.prompts_list_changed,
            NotificationKind::PromptsListChanged,
        )),
        "notifications/resources/updated" => {
            let uri = resource_update_uri(object)?;
            Some(Notification {
                kind: if filters.resource_subscriptions.contains(&uri) {
                    NotificationKind::ResourceUpdated
                } else {
                    NotificationKind::Other
                },
                subscription_id: subscription_id(object),
                resource_uri: Some(uri),
                ..Notification::default()
            })
        }
        "notifications/cancelled" => Some(Notification {
            kind: NotificationKind::SubscriptionCancelled,
            cancelled_request_id: cancelled_request_id(object),
            ..Notification::default()
        }),
        _ => Some(Notification::default()),
    }
}

/// Whether an acknowledgement grants exactly the filters that were asked for.
///
/// Fails closed on both sides: a grant that is missing a filter and a grant
/// that adds one are equally not the subscription that was requested.
fn acknowledgement_accepts_filters(object: &Map<String, Value>, filters: &Filters<'_>) -> bool {
    let Some(notifications) = object
        .get("params")
        .and_then(|params| params.get("notifications"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let expected_fields = usize::from(filters.tools_list_changed)
        + usize::from(filters.resources_list_changed)
        + usize::from(filters.prompts_list_changed)
        + usize::from(!filters.resource_subscriptions.is_empty());
    if notifications.len() != expected_fields {
        return false;
    }
    if !acknowledgement_boolean(notifications, "toolsListChanged", filters.tools_list_changed)
        || !acknowledgement_boolean(notifications, "resourcesListChanged", filters.resources_list_changed)
        || !acknowledgement_boolean(notifications, "promptsListChanged", filters.prompts_list_changed)
    {
        return false;
    }
    let acknowledged = notifications.get("resourceSubscriptions");
    if filters.resource_subscriptions.is_empty() {
        return acknowledged.is_none();
    }
    let Some(Value::Array(items)) = acknowledged else {
        return false;
    };
    items.len() == filters.resource_subscriptions.len()
        && items
            .iter()
            .zip(filters.resource_subscriptions)
            .all(|(item, expected)| item.as_str() == Some(*expected))
}

fn acknowledgement_boolean(object: &Map<String, Value>, name: &str, expected: bool) -> bool {
    match object.get(name) {
        None => !expected,
        Some(value) => expected && value == &Value::Bool(true),
    }
}

fn resource_update_uri(object: &Map<String, Value>) -> Option<&str> {
    let uri = object.get("params")?.as_object()?.get("uri").and_then(Value::as_str)?;
    if uri.is_empty() { None } else { Some(uri) }
}

fn subscription_id(object: &Map<String, Value>) -> Option<u64> {
    object
        .get("params")?
        .as_object()?
        .get("_meta")?
        .as_object()?
        .get(SUBSCRIPTION_ID_KEY)?
        .as_u64()
}

fn cancelled_request_id(object: &Map<String, Value>) -> Option<u64> {
    object.get("params")?.as_object()?.get("requestId")?.as_u64()
}

/// Writes the `subscriptions/listen` request that opens `filters`.
///
/// Only the filters that were asked for appear, so what the request names and
/// what the acknowledgement has to grant are the same list.
#[must_use]
pub fn build_listen_request(request_id: u64, filters: &Filters<'_>, app_version: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"subscriptions/listen\",\"params\":{{\"_meta\":{{\"io.modelcontextprotocol/protocolVersion\":\"{MODERN_PROTOCOL_VERSION}\",\"io.modelcontextprotocol/clientInfo\":{{\"name\":\"trogonai\",\"version\":",
    ));
    out.push_str(&crate::json_text::string(app_version));
    out.push_str("},\"io.modelcontextprotocol/clientCapabilities\":{}},\"notifications\":{");
    let mut first = true;
    let mut separate = |out: &mut String| {
        if !first {
            out.push(',');
        }
        first = false;
    };
    if filters.tools_list_changed {
        separate(&mut out);
        out.push_str("\"toolsListChanged\":true");
    }
    if filters.resources_list_changed {
        separate(&mut out);
        out.push_str("\"resourcesListChanged\":true");
    }
    if filters.prompts_list_changed {
        separate(&mut out);
        out.push_str("\"promptsListChanged\":true");
    }
    if !filters.resource_subscriptions.is_empty() {
        separate(&mut out);
        out.push_str("\"resourceSubscriptions\":");
        out.push('[');
        for (index, uri) in filters.resource_subscriptions.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&crate::json_text::string(uri));
        }
        out.push(']');
    }
    out.push_str("}}}");
    out
}

/// Checks that a listen response completes the exact request it answers.
///
/// # Errors
///
/// [`InvalidSubscriptionResponseError`] for anything that is not a complete result
/// carrying the request's own id in both places it has to appear.
pub fn validate_listen_response(body: &str, request_id: u64) -> Result<(), InvalidSubscriptionResponseError> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| InvalidSubscriptionResponseError)?;
    let object = parsed.as_object().ok_or(InvalidSubscriptionResponseError)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object.get("id").and_then(Value::as_u64) != Some(request_id)
    {
        return Err(InvalidSubscriptionResponseError);
    }
    let result = object
        .get("result")
        .and_then(Value::as_object)
        .ok_or(InvalidSubscriptionResponseError)?;
    if result.get("resultType").and_then(Value::as_str) != Some("complete") {
        return Err(InvalidSubscriptionResponseError);
    }
    let meta = result
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or(InvalidSubscriptionResponseError)?;
    if meta.get(SUBSCRIPTION_ID_KEY).and_then(Value::as_u64) != Some(request_id) {
        return Err(InvalidSubscriptionResponseError);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// Why a subscription stopped listening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FinishReason {
    /// It has not stopped.
    #[default]
    Running,
    /// The server closed the stream.
    Closed,
    /// The runtime asked it to stop.
    Cancelled,
    /// The server cannot subscribe on what it was asked for.
    Unsupported,
    /// The server wants credentials the runtime does not have.
    AuthenticationRequired,
    /// The session the subscription belonged to is gone.
    SessionExpired,
}

/// Why a legacy event stream's reader stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReaderFinish {
    /// The stream ended.
    Closed,
    /// The server asked for credentials.
    AuthenticationRequired,
}

/// A legacy event-stream reader whose ending the subscription reports as its
/// own.
///
/// The legacy transport keeps its own reader alive independently of the
/// subscription, so the subscription has nothing of its own to report and asks
/// the reader instead. The reader itself is a later-phase port, so the question
/// is asked through this seam.
pub trait ReaderStatus {
    /// Why the reader stopped, or `None` while it is still going.
    fn reader_finish_reason(&self) -> Option<ReaderFinish>;
}

/// Which transport is carrying a subscription's notifications.
#[derive(Clone, Copy)]
pub enum Transport<'reader> {
    /// A child process on the legacy protocol.
    LegacyStdio,
    /// Streamable HTTP on the legacy protocol.
    LegacyHttp,
    /// The legacy server-sent-events transport, which ends when its reader
    /// does.
    LegacySse(&'reader dyn ReaderStatus),
    /// A child process on the modern protocol.
    ModernStdio,
    /// Streamable HTTP on the modern protocol.
    ModernHttp,
}

impl std::fmt::Debug for Transport<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::LegacyStdio => "LegacyStdio",
            Self::LegacyHttp => "LegacyHttp",
            Self::LegacySse(_) => "LegacySse",
            Self::ModernStdio => "ModernStdio",
            Self::ModernHttp => "ModernHttp",
        })
    }
}

/// A pair of counters: how many times something was invalidated, and how far
/// the reader of that invalidation has caught up.
///
/// Two counters rather than a flag, because an invalidation raised while a
/// refresh is already in flight must not be cleared by that refresh finishing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Generations {
    raised: u64,
    handled: u64,
}

impl Generations {
    const fn unhandled(self) -> bool {
        self.raised != self.handled
    }

    const fn raise(&mut self) -> u64 {
        self.raised = self.raised.saturating_add(1);
        self.raised
    }

    /// Marks everything up to `generation` handled, unless something has been
    /// raised since.
    const fn clear_through(&mut self, generation: u64) {
        if self.raised == generation {
            self.handled = generation;
        }
    }
}

/// How many notifications a subscription has taken in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationStats {
    /// How many arrived.
    pub seen: u64,
    /// How many were folded into one another rather than acted on separately.
    pub coalesced: u64,
}

/// Everything one server's change subscription knows, apart from the listener
/// that feeds it.
#[derive(Debug)]
pub struct SubscriptionState<'reader> {
    transport: Transport<'reader>,
    connection_generation: u64,
    active_request_id: u64,
    active_generation: u64,
    acknowledged: bool,
    unsupported_filter: bool,
    tools: Generations,
    resources: Generations,
    resource_updates: Generations,
    prompts: Generations,
    resource_subscriptions: Vec<String>,
    listener_finished: bool,
    finish_reason: FinishReason,
    stats: NotificationStats,
    stop_requested: bool,
}

/// The right to publish against a subscription that was current when the right
/// was taken.
#[derive(Debug)]
pub struct CommitLock<'state, 'reader> {
    state: &'state mut SubscriptionState<'reader>,
}

impl<'reader> std::ops::Deref for CommitLock<'_, 'reader> {
    type Target = SubscriptionState<'reader>;

    fn deref(&self) -> &Self::Target {
        self.state
    }
}

impl std::ops::DerefMut for CommitLock<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.state
    }
}

impl<'reader> SubscriptionState<'reader> {
    /// A subscription that has just been opened and has heard nothing yet.
    #[must_use]
    pub fn new(transport: Transport<'reader>, connection_generation: u64, resource_subscriptions: Vec<String>) -> Self {
        Self {
            transport,
            connection_generation,
            active_request_id: 0,
            active_generation: 0,
            acknowledged: false,
            unsupported_filter: false,
            tools: Generations::default(),
            resources: Generations::default(),
            resource_updates: Generations::default(),
            prompts: Generations::default(),
            resource_subscriptions,
            listener_finished: false,
            finish_reason: FinishReason::Running,
            stats: NotificationStats::default(),
            stop_requested: false,
        }
    }

    /// Which connection this subscription belongs to.
    #[must_use]
    pub const fn connection_generation(&self) -> u64 {
        self.connection_generation
    }

    /// Asks the listener to stop at its next opportunity.
    pub const fn request_stop(&mut self) {
        self.stop_requested = true;
    }

    /// Whether a stop has been asked for.
    #[must_use]
    pub const fn stop_requested(&self) -> bool {
        self.stop_requested
    }

    /// How many times the tool catalog has been invalidated.
    #[must_use]
    pub const fn invalidation_generation(&self) -> u64 {
        self.tools.raised
    }

    /// Whether the tool catalog has been invalidated since it was last read.
    #[must_use]
    pub const fn has_invalidation(&self) -> bool {
        self.tools.unhandled()
    }

    /// Marks the tool catalog's invalidations handled up to `generation`.
    pub const fn clear_invalidation_through(&mut self, generation: u64) {
        self.tools.clear_through(generation);
    }

    const fn generations_for(&self, feature: FeatureInvalidation) -> Generations {
        match feature {
            FeatureInvalidation::Tools => self.tools,
            FeatureInvalidation::Resources
            | FeatureInvalidation::ResourceRead
            | FeatureInvalidation::ResourceTemplates => self.resources,
            FeatureInvalidation::Prompts => self.prompts,
        }
    }

    /// How many times `feature`'s catalog has been invalidated.
    ///
    /// Resources, resource templates and resource reads share one counter,
    /// because the server invalidates them with one notification.
    #[must_use]
    pub const fn invalidation_generation_for(&self, feature: FeatureInvalidation) -> u64 {
        self.generations_for(feature).raised
    }

    /// Whether `feature` has been invalidated since it was last read.
    ///
    /// A resource read is the one that answers to two counters: a changed
    /// resource list invalidates it, and so does an update to a resource it
    /// already holds.
    #[must_use]
    pub const fn has_invalidation_for(&self, feature: FeatureInvalidation) -> bool {
        if matches!(feature, FeatureInvalidation::ResourceRead) {
            return self.resources.unhandled() || self.resource_updates.unhandled();
        }
        self.generations_for(feature).unhandled()
    }

    /// Marks `feature`'s invalidations handled up to `generation`.
    pub const fn clear_invalidation_through_for(&mut self, feature: FeatureInvalidation, generation: u64) {
        match feature {
            FeatureInvalidation::Tools => self.tools.clear_through(generation),
            FeatureInvalidation::Resources
            | FeatureInvalidation::ResourceRead
            | FeatureInvalidation::ResourceTemplates => self.resources.clear_through(generation),
            FeatureInvalidation::Prompts => self.prompts.clear_through(generation),
        }
    }

    /// How many resource updates have arrived.
    #[must_use]
    pub const fn resource_update_generation(&self) -> u64 {
        self.resource_updates.raised
    }

    /// Marks resource updates handled up to `generation`.
    pub const fn clear_resource_updates_through(&mut self, generation: u64) {
        self.resource_updates.clear_through(generation);
    }

    /// Whether a resource update has arrived that has not been read yet.
    #[must_use]
    pub const fn has_resource_update(&self) -> bool {
        self.resource_updates.unhandled()
    }

    /// Whether anything at all is outstanding.
    #[must_use]
    pub const fn has_any_invalidation(&self) -> bool {
        self.tools.unhandled()
            || self.resources.unhandled()
            || self.prompts.unhandled()
            || self.resource_updates.unhandled()
    }

    /// Records that the server said `feature` changed, and returns the
    /// generation that raised.
    pub const fn raise_invalidation(&mut self, feature: FeatureInvalidation) -> u64 {
        match feature {
            FeatureInvalidation::Tools => self.tools.raise(),
            FeatureInvalidation::Resources
            | FeatureInvalidation::ResourceRead
            | FeatureInvalidation::ResourceTemplates => self.resources.raise(),
            FeatureInvalidation::Prompts => self.prompts.raise(),
        }
    }

    /// Records that the server said one subscribed resource changed.
    pub const fn raise_resource_update(&mut self) -> u64 {
        self.resource_updates.raise()
    }

    /// Whether this subscription asked to be told about `uri`.
    #[must_use]
    pub fn subscribes_to_resource(&self, uri: &str) -> bool {
        self.resource_subscriptions.iter().any(|held| held == uri)
    }

    /// Every resource this subscription asked to be told about.
    #[must_use]
    pub fn resource_subscriptions(&self) -> &[String] {
        &self.resource_subscriptions
    }

    /// Takes the right to publish, if the tool catalog is still current.
    ///
    /// Nothing is published against a subscription that already knows it is out
    /// of date, because publishing it would overwrite the invalidation with the
    /// stale answer that provoked it.
    pub fn lock_commit_if_current(&mut self) -> Option<CommitLock<'_, 'reader>> {
        if self.has_invalidation() {
            return None;
        }
        Some(CommitLock { state: self })
    }

    /// Takes the right to publish `feature`, if it is still current.
    pub fn lock_feature_commit_if_current(&mut self, feature: FeatureInvalidation) -> Option<CommitLock<'_, 'reader>> {
        if self.has_invalidation_for(feature) {
            return None;
        }
        Some(CommitLock { state: self })
    }

    /// Which request opened the subscription, and which generation of it this
    /// is.
    #[must_use]
    pub const fn identity(&self) -> crate::feature_cache::SubscriptionIdentity {
        crate::feature_cache::SubscriptionIdentity {
            request_id: self.active_request_id,
            generation: self.active_generation,
        }
    }

    /// Records the request the server accepted, and which attempt it was.
    pub const fn set_identity(&mut self, request_id: u64, generation: u64) {
        self.active_request_id = request_id;
        self.active_generation = generation;
    }

    /// Whether the server has acknowledged the subscription.
    #[must_use]
    pub const fn is_acknowledged(&self) -> bool {
        self.acknowledged
    }

    /// Records the server's acknowledgement.
    pub const fn acknowledge(&mut self) {
        self.acknowledged = true;
    }

    /// Forgets the acknowledgement, because a new attempt has to earn its own.
    pub const fn clear_acknowledgement(&mut self) {
        self.acknowledged = false;
    }

    /// Whether this protocol owes an acknowledgement before it delivers.
    ///
    /// Only the modern protocol does. A legacy subscription is live the moment
    /// it is opened, so waiting for an acknowledgement it never sends would
    /// leave it looking permanently half-open.
    #[must_use]
    pub const fn requires_acknowledgement(&self) -> bool {
        matches!(self.transport, Transport::ModernStdio | Transport::ModernHttp)
    }

    /// Whether the server refused the filters it was asked to subscribe on.
    #[must_use]
    pub const fn is_unsupported(&self) -> bool {
        self.unsupported_filter
    }

    /// Records that the server refused the filters.
    pub const fn mark_unsupported(&mut self) {
        self.unsupported_filter = true;
    }

    /// Whether the subscription has stopped delivering.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        match self.transport {
            Transport::LegacySse(reader) => reader.reader_finish_reason().is_some(),
            _ => self.listener_finished,
        }
    }

    /// Why it stopped, or that it has not.
    #[must_use]
    pub fn finish_reason(&self) -> FinishReason {
        match self.transport {
            Transport::LegacySse(reader) => match reader.reader_finish_reason() {
                None => FinishReason::Running,
                Some(ReaderFinish::Closed) => FinishReason::Closed,
                Some(ReaderFinish::AuthenticationRequired) => FinishReason::AuthenticationRequired,
            },
            _ => self.finish_reason,
        }
    }

    /// Records that the listener stopped, and why.
    pub const fn finish(&mut self, reason: FinishReason) {
        self.listener_finished = true;
        self.finish_reason = reason;
    }

    /// How many notifications have arrived, and how many were folded together.
    #[must_use]
    pub const fn notification_stats(&self) -> NotificationStats {
        self.stats
    }

    /// Records one notification arriving.
    pub const fn record_notification(&mut self, coalesced: bool) {
        self.stats.seen = self.stats.seen.saturating_add(1);
        if coalesced {
            self.stats.coalesced = self.stats.coalesced.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod subscription_state_tests;
