//! When a cached answer from an MCP server may still be used, and when it has
//! to be fetched again.
//!
//! Cache identity is a set of digests rather than the text it came from. A
//! partition is decided by what a request effectively was, and nothing here
//! needs to remember a header name or a credential to tell two of them apart.

use sha2::{Digest as _, Sha256};

mod constants;
use constants::{RETRY_INITIAL_MS, RETRY_MAX_ATTEMPT, RETRY_MAX_MS};

/// The digest a cache identity is made of.
pub type Digest = [u8; 32];

/// Whether an entry belongs to everybody or to one authenticated identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CacheScope {
    /// Reachable only by the identity that fetched it.
    Private,
    /// Reachable by anyone talking to this server.
    Public,
}

/// The server-side call an entry is the answer to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    /// `tools/list`.
    ToolsList,
    /// `resources/list`.
    ResourcesList,
    /// `resources/templates/list`.
    ResourceTemplatesList,
    /// `resources/read`.
    ResourceRead,
    /// `prompts/list`.
    PromptsList,
    /// `prompts/get`.
    PromptGet,
    /// `completion/complete`.
    Completion,
}

/// Everything that has to match before a cached answer is the answer to this
/// question.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// Which server answered.
    pub server_identity: Digest,
    /// Which protocol revision it answered on.
    pub protocol_version: Digest,
    /// Which call it was answering.
    pub capability: Capability,
    /// The arguments, normalized before hashing.
    pub normalized_arguments: Digest,
    /// Which authenticated identity the answer belongs to, for a private
    /// entry. A public entry has none, which is what lets two identities share
    /// it.
    pub private_auth_identity: Option<Digest>,
}

/// The parts a cache key is built out of, before they are hashed.
#[derive(Clone, Copy, Debug)]
pub struct CacheKeyInput<'request> {
    /// Whatever names the server.
    pub server_identity: &'request str,
    /// The negotiated protocol version.
    pub protocol_version: &'request str,
    /// The call being made.
    pub capability: Capability,
    /// The arguments in their normalized form.
    pub normalized_arguments: &'request str,
    /// Whether the answer is private to the caller.
    pub scope: CacheScope,
    /// The caller's authentication identity, used only when the scope is
    /// private.
    pub auth_identity: Digest,
}

/// Builds the cache key a request should be answered from.
#[must_use]
pub fn build_cache_key(input: CacheKeyInput<'_>) -> CacheKey {
    CacheKey {
        server_identity: digest(input.server_identity.as_bytes()),
        protocol_version: digest(input.protocol_version.as_bytes()),
        capability: input.capability,
        normalized_arguments: digest(input.normalized_arguments.as_bytes()),
        private_auth_identity: match input.scope {
            CacheScope::Private => Some(input.auth_identity),
            CacheScope::Public => None,
        },
    }
}

/// One request header, as sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header<'request> {
    /// The header name.
    pub name: &'request str,
    /// The header value.
    pub value: &'request str,
}

/// Produces an opaque partition identity without retaining header names or
/// credential values.
///
/// Header order is significant, because it is part of the effective request
/// identity: two requests that send the same headers in a different order are
/// not obviously the same request, and guessing that they are is how one
/// caller's answer reaches another.
#[must_use]
pub fn auth_identity(headers: &[Header<'_>]) -> Digest {
    let mut hash = Sha256::new();
    for header in headers {
        hash_length_prefixed(&mut hash, header.name.as_bytes());
        hash_length_prefixed(&mut hash, header.value.as_bytes());
    }
    hash.finalize().into()
}

/// How much an entry can still be trusted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Freshness {
    /// Inside its lifetime and believed current.
    #[default]
    Fresh,
    /// Past its lifetime, or invalidated, but still servable while a fresh one
    /// is fetched.
    Stale,
    /// A refresh is already in flight.
    Refreshing,
    /// The last refresh failed and the next one is not due yet.
    FailedRefresh,
}

/// The subscription an entry is kept current by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubscriptionIdentity {
    /// The request that opened the subscription.
    pub request_id: u64,
    /// Which generation of the subscription this is.
    pub generation: u64,
}

/// Everything known about a cached snapshot except its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotMetadata {
    /// The partition the snapshot belongs to.
    pub key: CacheKey,
    /// Which connection produced it.
    pub connection_generation: u64,
    /// Which catalog generation produced it.
    pub catalog_generation: u64,
    /// When it arrived.
    pub fetched_at_ms: u64,
    /// When it stops being fresh.
    pub expires_at_ms: u64,
    /// Whether it is private to one identity.
    pub scope: CacheScope,
    /// How much it can still be trusted.
    pub freshness: Freshness,
    /// How many refreshes have failed in a row.
    pub refresh_attempt: u8,
    /// When the next refresh may be attempted.
    pub retry_at_ms: u64,
    /// A digest of the contents, so an unchanged refresh can be recognized.
    pub content_digest: Digest,
    /// The subscription keeping it current, if there is one.
    pub subscription: Option<SubscriptionIdentity>,
}

fn expiry_from_ttl(fetched_at_ms: u64, ttl_ms: u64) -> u64 {
    fetched_at_ms.saturating_add(ttl_ms)
}

/// When a page received at `received_at_ms` stops being fresh.
///
/// A page carries its own time of arrival rather than the time the whole
/// paginated answer finished, because the server made no promise about the
/// pages it had not sent yet.
#[must_use]
pub fn page_expiry(protocol: Protocol, received_at_ms: u64, ttl_ms: Option<u64>) -> u64 {
    expiry_from_ttl(received_at_ms, snapshot_ttl(protocol, ttl_ms))
}

/// The earlier of an expiry already decided and one more page's.
///
/// A paginated answer is only as fresh as its shortest-lived page.
#[must_use]
pub fn earliest_expiry(current: Option<u64>, page_expiry_ms: u64) -> u64 {
    current.map_or(page_expiry_ms, |expiry_ms| expiry_ms.min(page_expiry_ms))
}

/// What to do about a cached snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefreshAction {
    /// Serve the snapshot; it is current.
    Hit,
    /// Fetch a fresh one.
    Refresh,
    /// A refresh failed recently; wait before trying again.
    RetryLater,
    /// A refresh is already in flight.
    AlreadyRefreshing,
}

/// What to do about a cached snapshot, and whether it may be served meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RefreshDecision {
    /// What to do about fetching.
    pub action: RefreshAction,
    /// Whether the snapshot in hand may be served while that happens.
    pub may_serve_snapshot: bool,
}

/// Decides what a request should do with the snapshot it found.
///
/// The one case that may not serve what it found is a partition mismatch: that
/// snapshot is somebody else's answer, and serving it while fetching the right
/// one is the failure this whole module exists to prevent.
#[must_use]
pub fn decide_refresh(
    metadata: &SnapshotMetadata,
    requested_key: &CacheKey,
    now_ms: u64,
    invalidated: bool,
) -> RefreshDecision {
    if metadata.key != *requested_key {
        return RefreshDecision {
            action: RefreshAction::Refresh,
            may_serve_snapshot: false,
        };
    }
    let action = match metadata.freshness {
        Freshness::Refreshing => RefreshAction::AlreadyRefreshing,
        Freshness::FailedRefresh if now_ms < metadata.retry_at_ms => RefreshAction::RetryLater,
        Freshness::Fresh if !invalidated && now_ms < metadata.expires_at_ms => RefreshAction::Hit,
        _ => RefreshAction::Refresh,
    };
    RefreshDecision {
        action,
        may_serve_snapshot: true,
    }
}

/// How fresh a snapshot really is, once the clock and any invalidation are
/// taken into account.
///
/// A refresh already under way keeps its own state: it says what is being done
/// about the entry, which is more than the clock knows.
#[must_use]
pub fn effective_freshness(metadata: &SnapshotMetadata, now_ms: u64, invalidated: bool) -> Freshness {
    match metadata.freshness {
        Freshness::Refreshing | Freshness::FailedRefresh => metadata.freshness,
        Freshness::Fresh | Freshness::Stale => {
            if invalidated || now_ms >= metadata.expires_at_ms {
                Freshness::Stale
            } else {
                Freshness::Fresh
            }
        }
    }
}

/// Marks a snapshot as having a refresh in flight.
#[must_use]
pub const fn begin_refresh(metadata: &SnapshotMetadata) -> SnapshotMetadata {
    SnapshotMetadata {
        freshness: Freshness::Refreshing,
        ..*metadata
    }
}

/// Marks a snapshot as no longer fresh without starting a fetch.
///
/// Expiry and retry bookkeeping are cleared so the next reader treats the
/// entry as stale immediately rather than waiting for a clock that may never
/// arrive.
#[must_use]
pub fn request_refresh(metadata: &SnapshotMetadata) -> SnapshotMetadata {
    SnapshotMetadata {
        expires_at_ms: 0,
        retry_at_ms: 0,
        freshness: if metadata.freshness == Freshness::Refreshing {
            Freshness::Refreshing
        } else {
            Freshness::Stale
        },
        ..*metadata
    }
}

/// How long to wait before the attempt after `attempt` failures.
///
/// The backoff doubles and then stops doubling, so a server that is down does
/// not turn into a request every hundred milliseconds and does not turn into a
/// wait nobody comes back from either.
#[must_use]
pub fn retry_delay_ms(attempt: u8) -> u64 {
    let mut delay = RETRY_INITIAL_MS;
    let mut remaining = attempt.min(RETRY_MAX_ATTEMPT);
    while remaining > 0 {
        delay = delay.saturating_mul(2).min(RETRY_MAX_MS);
        remaining -= 1;
    }
    delay
}

/// Records a failed refresh without disturbing what is still cached.
///
/// The snapshot, its digest and its generations are all left as they were: a
/// refresh that failed learned nothing, so the last thing that did succeed is
/// still the best answer available.
#[must_use]
pub fn failed_refresh(metadata: &SnapshotMetadata, now_ms: u64) -> SnapshotMetadata {
    SnapshotMetadata {
        freshness: Freshness::FailedRefresh,
        refresh_attempt: metadata.refresh_attempt.saturating_add(1).min(RETRY_MAX_ATTEMPT),
        retry_at_ms: now_ms.saturating_add(retry_delay_ms(metadata.refresh_attempt)),
        ..*metadata
    }
}

/// Whether a refresh that came back may replace what is cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReplacementDecision {
    /// The answer was fetched against state that has since moved on.
    RejectStaleGeneration,
    /// The answer is to a different question than the one cached.
    RejectCacheKey,
    /// The contents are unchanged; only the freshness bookkeeping moves.
    MetadataOnly,
    /// The contents changed; replace the whole snapshot.
    ReplaceSnapshot,
}

/// Decides whether a refresh may be written back over what is cached.
///
/// Both generations have to still match, because a refresh started before a
/// reconnection or a catalog change is an answer about a server that no longer
/// exists in that form.
#[must_use]
pub fn authorize_replacement(
    current: &SnapshotMetadata,
    source_connection_generation: u64,
    source_catalog_generation: u64,
    active_key: &CacheKey,
    replacement_key: &CacheKey,
    replacement_content_digest: &Digest,
) -> ReplacementDecision {
    if current.connection_generation != source_connection_generation
        || current.catalog_generation != source_catalog_generation
    {
        return ReplacementDecision::RejectStaleGeneration;
    }
    if active_key != replacement_key {
        return ReplacementDecision::RejectCacheKey;
    }
    if current.content_digest == *replacement_content_digest {
        return ReplacementDecision::MetadataOnly;
    }
    ReplacementDecision::ReplaceSnapshot
}

/// Which protocol revision a cached answer was fetched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    /// One of the superseded MCP revisions.
    Legacy,
    /// The current revision.
    Modern,
}

fn snapshot_ttl(protocol: Protocol, ttl_ms: Option<u64>) -> u64 {
    match (ttl_ms, protocol) {
        (Some(ttl_ms), _) => ttl_ms,
        (None, Protocol::Modern) => 0,
        (None, Protocol::Legacy) => u64::MAX,
    }
}

/// What a server notification was about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NotificationKind {
    /// The server accepted a subscription.
    SubscriptionAcknowledged,
    /// The server cannot subscribe on the filter it was given.
    SubscriptionFilterUnsupported,
    /// The tool list changed.
    ToolsListChanged,
    /// The resource list changed.
    ResourcesListChanged,
    /// One resource changed.
    ResourceUpdated,
    /// The prompt list changed.
    PromptsListChanged,
    /// The server ended a subscription.
    SubscriptionCancelled,
    /// Something this module has no opinion about.
    #[default]
    Other,
}

/// A notification as it arrived.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Notification<'notification> {
    /// What it is about.
    pub kind: NotificationKind,
    /// Which subscription it belongs to.
    pub subscription_id: Option<u64>,
    /// Which request the server is cancelling.
    pub cancelled_request_id: Option<u64>,
    /// Which resource changed.
    pub resource_uri: Option<&'notification str>,
}

/// What the connection believes about the subscription a notification claims
/// to belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubscriptionExpectation {
    /// Which protocol the connection speaks.
    pub protocol: Protocol,
    /// Whether the server advertised the capability at all.
    pub capability_advertised: bool,
    /// The connection generation now in force.
    pub connection_generation: u64,
    /// The connection generation the notification arrived on.
    pub event_connection_generation: u64,
    /// The subscription this connection opened, if it opened one.
    pub subscription: Option<SubscriptionIdentity>,
    /// Whether that subscription has been acknowledged yet.
    pub acknowledged: bool,
}

/// What a notification should cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotificationDecision {
    /// The subscription is now live.
    Acknowledge,
    /// Whatever the notification is about is no longer current.
    Invalidate,
    /// The server ended the subscription.
    CloseSubscription,
    /// The server cannot honour the subscription as asked.
    CloseUnsupported,
    /// The server never advertised this capability.
    IgnoreUnadvertised,
    /// The notification is missing the field that says what it applies to.
    IgnoreMalformed,
    /// The same thing has already been acted on.
    IgnoreDuplicate,
    /// The notification belongs to a connection or subscription that has since
    /// been replaced.
    IgnoreLateGeneration,
    /// Nothing here subscribes to that.
    IgnoreUnrelated,
}

/// Decides what a server notification should cause.
///
/// Legacy servers send list-changed notifications with nothing to correlate
/// them by, so on that protocol the notification itself is the whole evidence
/// and any of the four list-changed kinds invalidates. Modern servers correlate
/// against a subscription, and a notification that names the wrong one is not
/// acted on however plausible it looks.
#[must_use]
pub fn classify_notification(
    expectation: &SubscriptionExpectation,
    notification: &Notification<'_>,
) -> NotificationDecision {
    if !expectation.capability_advertised {
        return NotificationDecision::IgnoreUnadvertised;
    }
    if expectation.connection_generation != expectation.event_connection_generation {
        return NotificationDecision::IgnoreLateGeneration;
    }
    if expectation.protocol == Protocol::Legacy {
        return match notification.kind {
            NotificationKind::ToolsListChanged
            | NotificationKind::ResourcesListChanged
            | NotificationKind::ResourceUpdated
            | NotificationKind::PromptsListChanged => NotificationDecision::Invalidate,
            _ => NotificationDecision::IgnoreUnrelated,
        };
    }

    let Some(subscription) = expectation.subscription else {
        return NotificationDecision::IgnoreLateGeneration;
    };
    match notification.kind {
        NotificationKind::SubscriptionAcknowledged => {
            match correlate(notification.subscription_id, subscription.request_id) {
                Some(decision) => decision,
                None if expectation.acknowledged => NotificationDecision::IgnoreDuplicate,
                None => NotificationDecision::Acknowledge,
            }
        }
        NotificationKind::SubscriptionFilterUnsupported => {
            match correlate(notification.subscription_id, subscription.request_id) {
                Some(decision) => decision,
                None if expectation.acknowledged => NotificationDecision::IgnoreDuplicate,
                None => NotificationDecision::CloseUnsupported,
            }
        }
        NotificationKind::ToolsListChanged
        | NotificationKind::ResourcesListChanged
        | NotificationKind::ResourceUpdated
        | NotificationKind::PromptsListChanged => {
            match correlate(notification.subscription_id, subscription.request_id) {
                Some(decision) => decision,
                None if expectation.acknowledged => NotificationDecision::Invalidate,
                None => NotificationDecision::IgnoreLateGeneration,
            }
        }
        NotificationKind::SubscriptionCancelled => {
            match correlate(notification.cancelled_request_id, subscription.request_id) {
                Some(NotificationDecision::IgnoreMalformed) => NotificationDecision::IgnoreMalformed,
                Some(_) => NotificationDecision::IgnoreLateGeneration,
                None => NotificationDecision::CloseSubscription,
            }
        }
        NotificationKind::Other => NotificationDecision::IgnoreUnrelated,
    }
}

fn correlate(claimed: Option<u64>, expected: u64) -> Option<NotificationDecision> {
    match claimed {
        None => Some(NotificationDecision::IgnoreMalformed),
        Some(claimed) if claimed != expected => Some(NotificationDecision::IgnoreLateGeneration),
        Some(_) => None,
    }
}

/// Whether an invalidation should join a refresh already queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoalesceDecision {
    /// Queue a refresh.
    Enqueue,
    /// A refresh is already queued; this one folds into it.
    AlreadyPending,
    /// Nothing to queue.
    Ignore,
}

/// Folds an invalidation into whatever refresh is already queued.
///
/// A server that sends five list-changed notifications for one change should
/// cost one refresh.
#[must_use]
pub const fn decide_coalesce(pending: bool, notification: NotificationDecision) -> CoalesceDecision {
    if !matches!(notification, NotificationDecision::Invalidate) {
        return CoalesceDecision::Ignore;
    }
    if pending {
        CoalesceDecision::AlreadyPending
    } else {
        CoalesceDecision::Enqueue
    }
}

/// Hashes bytes into a cache identity.
#[must_use]
pub fn digest(bytes: &[u8]) -> Digest {
    Sha256::digest(bytes).into()
}

fn hash_length_prefixed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

#[cfg(test)]
mod tests;
