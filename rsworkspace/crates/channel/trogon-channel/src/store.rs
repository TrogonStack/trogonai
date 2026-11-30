use crate::agent_port::AgentSessionId;
use crate::conversation::{ConversationId, ConversationRecord};
use crate::conversation_key::ConversationKey;
use crate::endpoint::{Endpoint, PrincipalId};
use crate::event::{MessageRef, PlatformRef};
use crate::media_record::{MediaOutcome, MediaRecord};
use async_nats::jetstream;
use bytes::Bytes;
use futures::{Stream, TryStreamExt as _};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::{info, warn};
use trogon_nats::jetstream::object_store::ProvisionObjectStoreError;
use trogon_nats::jetstream::{
    NatsObjectStore, is_create_key_already_exists, is_create_key_value_already_exists, is_get_key_value_not_found,
};
use trogon_std::NowV7;

mod constants;
#[cfg(test)]
mod tests;

use constants::{HANDLED_RETENTION, MEDIA_RETENTION, REWATCH_PAUSE};

#[derive(Debug, thiserror::Error)]
pub enum ChannelStoreError {
    #[error("failed to open KV bucket {bucket}: {source}")]
    OpenBucket {
        bucket: String,
        #[source]
        source: async_nats::jetstream::context::KeyValueError,
    },
    #[error("failed to create KV bucket {bucket}: {source}")]
    CreateBucket {
        bucket: String,
        #[source]
        source: async_nats::jetstream::context::CreateKeyValueError,
    },
    #[error("KV read failed: {0}")]
    Read(#[from] async_nats::jetstream::kv::EntryError),
    #[error("KV write failed: {0}")]
    Write(#[from] async_nats::jetstream::kv::PutError),
    #[error("stored record is not valid JSON: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("failed to list conversation bindings")]
    ListBindings(#[source] async_nats::jetstream::kv::HistoryError),
    #[error("failed to read a conversation binding while listing them")]
    ReadBindingKey(#[source] async_nats::jetstream::kv::WatcherError),
    #[error("failed to forget an idle conversation")]
    Forget(#[source] async_nats::jetstream::kv::PurgeError),
    #[error("failed to link a chat to the principal who spoke in it")]
    Adopt(#[source] async_nats::jetstream::kv::CreateError),
    #[error("failed to record who opened a chat")]
    RecordAdoption(#[source] async_nats::jetstream::kv::UpdateError),
    #[error("failed to record that an attachment could not be fetched")]
    RecordFailure(#[source] async_nats::jetstream::kv::CreateError),
    #[error("failed to mark a conversation active")]
    MarkActive(#[source] async_nats::jetstream::kv::UpdateError),
    /// The conversation record was written but binding its endpoint failed. The
    /// record has been rolled back, so the store is as it was before the call.
    #[error("failed to bind {conversation_key} to new conversation {conversation}: {source}")]
    BindEndpoint {
        /// The endpoint's key, or the endpoint-and-thread key of a thread.
        conversation_key: String,
        conversation: ConversationId,
        #[source]
        source: ReserveEndpointError,
    },
    /// Binding failed and so did the rollback, so the conversation record is
    /// still in the bucket with nothing pointing at it. Both failures are kept
    /// typed: the operator needs the key to sweep, and the cause to know why.
    #[error(
        "failed to bind {conversation_key} to new conversation {conversation} ({bind_error}), \
         and removing the now-unreachable conversation record failed too: {source}"
    )]
    OrphanedConversation {
        conversation_key: String,
        conversation: ConversationId,
        bind_error: ReserveEndpointError,
        #[source]
        source: async_nats::jetstream::kv::DeleteError,
    },
}

/// Why an endpoint could not be pointed at a new conversation. Four ways in:
/// an unbound endpoint is claimed with a create, one left pointing at a record
/// that is gone is re-pointed with a compare-and-swap, and a lost claim has to
/// be read and followed before either of those is decided.
#[derive(Debug, thiserror::Error)]
pub enum ReserveEndpointError {
    #[error(transparent)]
    Claim(#[from] async_nats::jetstream::kv::CreateError),
    /// The stale binding moved between the read and the swap, so another writer
    /// re-pointed the endpoint first.
    #[error(transparent)]
    Repoint(#[from] async_nats::jetstream::kv::UpdateError),
    /// The claim that won could not be read back, so there is no telling whether
    /// to yield to it or take it over.
    #[error("the claim on the endpoint could not be read back: {0}")]
    Inspect(#[from] async_nats::jetstream::kv::EntryError),
    /// The claim was read but the conversation it leads to was not.
    #[error(transparent)]
    Follow(#[from] BoundConversationError),
}

/// Why the conversation an encoded binding leads to could not be read. Narrower
/// than [`ChannelStoreError`] so that a reservation still holding an unbound
/// record can carry the cause into [`ReserveEndpointError`] on its way out,
/// rather than the two error types nesting inside one another.
#[derive(Debug, thiserror::Error)]
pub enum BoundConversationError {
    #[error("KV read failed: {0}")]
    Read(#[from] async_nats::jetstream::kv::EntryError),
    #[error("stored record is not valid JSON: {0}")]
    Decode(#[from] serde_json::Error),
}

impl From<BoundConversationError> for ChannelStoreError {
    fn from(error: BoundConversationError) -> Self {
        match error {
            BoundConversationError::Read(source) => Self::Read(source),
            BoundConversationError::Decode(source) => Self::Decode(source),
        }
    }
}

/// A thread's conversation found idle, as [`ChannelStore::forget_thread`]
/// needs it: where it is bound, the revisions its binding and record were
/// read at, and the session it holds.
#[derive(Debug, Clone)]
pub struct IdleThread {
    binding: String,
    binding_revision: u64,
    id: ConversationId,
    record_revision: u64,
    record: ConversationRecord,
}

impl IdleThread {
    /// The thread's binding key, for logs.
    pub fn binding(&self) -> &str {
        &self.binding
    }

    /// The agent session the thread held when it was found idle.
    pub fn session(&self) -> Option<&AgentSessionId> {
        self.record.current_session.as_ref()
    }
}

/// An entry that holds a value, as opposed to the marker a delete or purge
/// leaves in its place, which [`jetstream::kv::Store::entry`] also returns.
fn live(entry: Option<jetstream::kv::Entry>) -> Option<jetstream::kv::Entry> {
    entry.filter(|entry| entry.operation == jetstream::kv::Operation::Put)
}

/// What [`ChannelStore::adopt_room`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Adopted {
    /// This call linked the room, in its own name.
    Opened(PrincipalId),
    /// Someone else linked it first; this is who owns it.
    AlreadyOwned(PrincipalId),
}

impl Adopted {
    pub fn principal(self) -> PrincipalId {
        match self {
            Self::Opened(principal) | Self::AlreadyOwned(principal) => principal,
        }
    }
}

/// What [`ChannelStore::forget_thread`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetOutcome {
    /// The record and the binding are gone.
    Forgotten,
    /// A turn touched the thread after it was found idle, so it was left as
    /// it is.
    Revived,
}

/// What [`ChannelStore::mark_active`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// The record now says the conversation is active.
    Marked,
    /// The conversation was forgotten under the turn (an idle sweep won the
    /// race); the turn has to start a new one.
    Gone,
}

/// What [`ChannelStore::record_media`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaWrite {
    /// The record is the attachment's outcome now.
    Written,
    /// An outcome was there already and a failure does not replace it.
    AlreadyRecorded,
}

/// Which conversation an endpoint is bound to once
/// [`ChannelStore::create_conversation`] returns.
#[derive(Debug)]
pub enum EndpointBinding {
    /// The record handed in is the endpoint's conversation now.
    Created(ConversationId),
    /// The endpoint was claimed between the caller's lookup and this
    /// reservation, so the winner's conversation is the one the endpoint feeds
    /// and the record this call would have added has been rolled back. The
    /// caller has to continue with what comes back here: its own record is
    /// gone, and a second conversation on one endpoint would split the history
    /// a user sees as one chat.
    AlreadyBound(ConversationId, ConversationRecord),
}

impl EndpointBinding {
    /// The conversation this endpoint's next message belongs to, and the record
    /// to carry on with. `mine` is the record the caller built for the
    /// reservation, and it survives only if the reservation was won; losing the
    /// claim means continuing on the winner's record instead, so the caller
    /// cannot be left holding one that nothing routes to.
    ///
    /// Which way it went is reported here rather than by the caller, because
    /// only one of the two is a race worth reading in a log and every caller
    /// wants the same pair out of it.
    pub fn into_conversation(
        self,
        key: &ConversationKey,
        mine: ConversationRecord,
    ) -> (ConversationId, ConversationRecord) {
        match self {
            Self::Created(id) => {
                info!(conversation = %id, conversation_key = %key, agent = %mine.agent_id, "Created conversation");
                (id, mine)
            }
            Self::AlreadyBound(id, bound) => {
                info!(
                    conversation = %id,
                    conversation_key = %key,
                    agent = %bound.agent_id,
                    "Endpoint was bound while this conversation was being created; continuing on the one already bound"
                );
                (id, bound)
            }
        }
    }
}

/// What we know about a principal beyond its id.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrincipalRecord {
    pub display_name: Option<String>,
    /// For a room's principal, the person whose message opened the room: the
    /// one record of why a room is answered, kept where the link is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted_by: Option<PrincipalId>,
}

impl PrincipalRecord {
    /// The record of a room `adopter` opened.
    fn opened_by(adopter: &PrincipalId) -> Self {
        Self {
            display_name: None,
            adopted_by: Some(adopter.clone()),
        }
    }
}

/// The four registries behind conversations, all JetStream KV, all owned by
/// exactly one worker, the bridge, plus the short-lived record of which
/// messages it has already answered. Config files never hold this state; the
/// admin surface that seeds/mutates it is out of band by design.
pub struct ChannelStore {
    principals: jetstream::kv::Store,
    endpoints: jetstream::kv::Store,
    bindings: jetstream::kv::Store,
    conversations: jetstream::kv::Store,
    handled: jetstream::kv::Store,
    media: jetstream::kv::Store,
}

/// The config every registry bucket is created with.
fn registry_bucket(bucket: String) -> jetstream::kv::Config {
    jetstream::kv::Config {
        bucket,
        history: 5,
        storage: jetstream::stream::StorageType::File,
        ..Default::default()
    }
}

/// The handled-message bucket: one marker per key, expiring on its own so the
/// bucket never needs sweeping.
/// A bucket of single-value keys that forget themselves after `max_age`: the
/// handled bucket, and the media readiness bucket of ADR#0044, which keeps one
/// outcome per attachment as long as the media itself.
fn expiring_bucket(bucket: String, max_age: Duration) -> jetstream::kv::Config {
    jetstream::kv::Config {
        bucket,
        history: 1,
        max_age,
        storage: jetstream::stream::StorageType::File,
        ..Default::default()
    }
}

/// Open the object store an attachment's bytes are kept in, creating it if
/// need be. A `ready` record's `object_ref` names an object here, so it is
/// provisioned beside the records, with their retention, rather than by each
/// downloader.
pub async fn ensure_media_objects(
    js: &jetstream::Context,
    prefix: &str,
) -> Result<NatsObjectStore, ProvisionObjectStoreError> {
    NatsObjectStore::provision(
        js,
        jetstream::object_store::Config {
            bucket: format!("channel_media_objects_{prefix}"),
            max_age: MEDIA_RETENTION,
            ..Default::default()
        },
    )
    .await
}

/// Opens a bucket, creating it only when JetStream says it is not there.
///
/// A get that failed for any other reason (a request timeout, a denied
/// `STREAM.INFO`) is surfaced instead of being read as absence. The bucket
/// probably does exist in that case, and `STREAM.CREATE` silently applies some
/// divergent fields as an in-place update of the existing stream, so falling
/// through would let a momentary read failure reconfigure live storage.
async fn ensure_bucket(
    js: &jetstream::Context,
    config: jetstream::kv::Config,
) -> Result<jetstream::kv::Store, ChannelStoreError> {
    match js.get_key_value(&config.bucket).await {
        Ok(store) => Ok(store),
        Err(source) if is_get_key_value_not_found(&source) => create_bucket(js, config).await,
        Err(source) => Err(ChannelStoreError::OpenBucket {
            bucket: config.bucket,
            source,
        }),
    }
}

/// The half of [`ensure_bucket`] that runs once the bucket has been found
/// missing, split out so the interleaving it exists to survive can be staged
/// rather than raced for: another replica creating the same bucket, with a
/// config of its own, in the window this call opens.
async fn create_bucket(
    js: &jetstream::Context,
    config: jetstream::kv::Config,
) -> Result<jetstream::kv::Store, ChannelStoreError> {
    let bucket = config.bucket.clone();
    info!(bucket = %bucket, "Creating channel KV bucket");
    match js.create_key_value(config).await {
        Ok(store) => Ok(store),
        // Another replica created it between the get and the create, which is
        // the one already-exists that means the bucket is ready rather than
        // that provisioning went wrong.
        Err(source) if is_create_key_value_already_exists(&source) => match js.get_key_value(&bucket).await {
            Ok(store) => Ok(store),
            Err(source) => Err(ChannelStoreError::OpenBucket { bucket, source }),
        },
        Err(source) => Err(ChannelStoreError::CreateBucket { bucket, source }),
    }
}

impl ChannelStore {
    pub async fn ensure(js: &jetstream::Context, prefix: &str) -> Result<Self, ChannelStoreError> {
        Ok(Self {
            principals: ensure_bucket(js, registry_bucket(format!("channel_principals_{prefix}"))).await?,
            endpoints: ensure_bucket(js, registry_bucket(format!("channel_endpoints_{prefix}"))).await?,
            bindings: ensure_bucket(js, registry_bucket(format!("channel_bindings_{prefix}"))).await?,
            conversations: ensure_bucket(js, registry_bucket(format!("channel_conversations_{prefix}"))).await?,
            handled: ensure_bucket(
                js,
                expiring_bucket(format!("channel_handled_{prefix}"), HANDLED_RETENTION),
            )
            .await?,
            media: ensure_bucket(js, expiring_bucket(format!("channel_media_{prefix}"), MEDIA_RETENTION)).await?,
        })
    }

    /// Whether this endpoint's message was already answered. Redelivery is
    /// at-least-once, so a message whose reply went out but whose ack did not
    /// comes back; this is what keeps it from being answered twice.
    pub async fn is_handled(&self, endpoint: &Endpoint, message: &MessageRef) -> Result<bool, ChannelStoreError> {
        Ok(self.handled.get(message.kv_key(endpoint)).await?.is_some())
    }

    /// Record that this endpoint's message has been answered. Written after the
    /// reply and before the ack, so the only window left for a duplicate is a
    /// crash between sending the reply and this write.
    pub async fn mark_handled(&self, endpoint: &Endpoint, message: &MessageRef) -> Result<(), ChannelStoreError> {
        self.handled.put(message.kv_key(endpoint), "1".into()).await?;
        Ok(())
    }

    /// Identity: which principal owns this endpoint. `None` means the
    /// endpoint is unknown and the bridge must reject the message; this is
    /// the access-control mechanism.
    pub async fn principal_for(&self, endpoint: &Endpoint) -> Result<Option<PrincipalId>, ChannelStoreError> {
        match self.endpoints.get(endpoint.kv_key()).await? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    /// Register a principal and map an endpoint to it (idempotent).
    pub async fn link_endpoint(
        &self,
        principal: &PrincipalId,
        record: &PrincipalRecord,
        endpoint: &Endpoint,
    ) -> Result<(), ChannelStoreError> {
        self.principals
            .put(principal.as_str(), serde_json::to_vec(record)?.into())
            .await?;
        self.endpoints
            .put(endpoint.kv_key(), serde_json::to_vec(principal)?.into())
            .await?;
        Ok(())
    }

    /// Link a room no principal owns yet in its own name ([`PrincipalId::room`]),
    /// recording `adopter` as who opened it. Claimed rather than written, so of
    /// two adoptions racing for one room the first wins; both continue with the
    /// room's principal, which comes back here with whether this call won.
    ///
    /// The record goes before the claim, because a claim is what a retry goes
    /// by: once the room is linked no message adopts it again, so a record
    /// written after would never be completed if it failed. It is written at the
    /// revision read before the room was seen unowned, and written again once
    /// the claim is won, so an adoption that lost cannot leave its own sender
    /// named: before the second write it is overwritten, after it is refused.
    pub async fn adopt_room(&self, adopter: &PrincipalId, room: &Endpoint) -> Result<Adopted, ChannelStoreError> {
        let recorded = self.principals.entry(PrincipalId::room(room).as_str()).await?;
        if let Some(owner) = self.principal_for(room).await? {
            return Ok(Adopted::AlreadyOwned(owner));
        }
        self.record_adoption(adopter, room, recorded.map_or(0, |entry| entry.revision))
            .await?;
        self.claim_room(adopter, room).await
    }

    /// Names `adopter` on the room's record, unless the record has moved on from
    /// `revision`: a racing adoption has put its own there, and the claim decides
    /// whose stays.
    async fn record_adoption(
        &self,
        adopter: &PrincipalId,
        room: &Endpoint,
        revision: u64,
    ) -> Result<(), ChannelStoreError> {
        let record = serde_json::to_vec(&PrincipalRecord::opened_by(adopter))?;
        match self
            .principals
            .update(PrincipalId::room(room).as_str(), record.into(), revision)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == jetstream::kv::UpdateErrorKind::WrongLastRevision => Ok(()),
            Err(e) => Err(ChannelStoreError::RecordAdoption(e)),
        }
    }

    /// Links a room whose adoption is recorded. A room closed by deleting its
    /// link is claimable again: a create takes over the marker a delete leaves.
    async fn claim_room(&self, adopter: &PrincipalId, room: &Endpoint) -> Result<Adopted, ChannelStoreError> {
        let principal = PrincipalId::room(room);
        let record = serde_json::to_vec(&PrincipalRecord::opened_by(adopter))?;
        match self
            .endpoints
            .create(room.kv_key(), serde_json::to_vec(&principal)?.into())
            .await
        {
            Ok(_) => {}
            Err(e) if is_create_key_already_exists(&e) => {
                return match self.principal_for(room).await? {
                    Some(owner) => Ok(Adopted::AlreadyOwned(owner)),
                    None => Err(ChannelStoreError::Adopt(e)),
                };
            }
            Err(e) => return Err(ChannelStoreError::Adopt(e)),
        }
        // Logged, not failed: the room is open and a record of it is there, and
        // only a race could make it name another sender.
        if let Err(e) = self.principals.put(principal.as_str(), record.into()).await {
            tracing::warn!(error = %e, room = %room, adopted_by = %adopter, "Failed to settle who a room's record says opened it");
        }
        Ok(Adopted::Opened(principal))
    }

    /// Binding: which conversation this endpoint, or this thread of it,
    /// currently feeds.
    pub async fn conversation_for(
        &self,
        key: &ConversationKey,
    ) -> Result<Option<(ConversationId, ConversationRecord)>, ChannelStoreError> {
        Ok(self.bound_conversation(self.bindings.get(key.kv_key()).await?).await?)
    }

    /// The conversation an encoded binding leads to. An endpoint with no binding
    /// and one bound to a record that is no longer there answer alike, because
    /// neither routes anywhere: the next message for that endpoint has to open a
    /// conversation either way.
    async fn bound_conversation(
        &self,
        binding: Option<impl AsRef<[u8]>>,
    ) -> Result<Option<(ConversationId, ConversationRecord)>, BoundConversationError> {
        let Some(bytes) = binding else {
            return Ok(None);
        };
        let id: ConversationId = serde_json::from_slice(bytes.as_ref())?;
        match self.conversations.get(id.as_str()).await? {
            Some(bytes) => Ok(Some((id, serde_json::from_slice(&bytes)?))),
            None => Ok(None),
        }
    }

    /// Create a conversation and bind an endpoint to it. Routing policy runs
    /// before this call (it decided `record.agent_id`); after it, the binding
    /// is sticky.
    ///
    /// The record has to be written before the binding, so that no binding is
    /// ever briefly visible pointing at a record that does not exist. That
    /// leaves the opposite exposure: a binding write that fails would strand a
    /// record nothing can reach. It is rolled back before the error returns,
    /// because each attempt generates a fresh id, so without the rollback every
    /// redelivery of one message would leave another unreachable record behind.
    ///
    /// The binding is claimed rather than overwritten. Callers reach this after
    /// a lookup found the endpoint unbound, and two workers can hold that answer
    /// at once; an overwrite would let the loser's binding bury the winner's
    /// conversation, and the buried record is unreachable forever because
    /// nothing else knows its id. Losing the claim is therefore not a failure:
    /// the winner's conversation comes back instead ([`EndpointBinding`]).
    ///
    /// A claim also has to cope with a binding that points at a record that is
    /// no longer there (see `a_binding_with_no_conversation_record_reads_as_unbound`),
    /// which reads as unbound and so arrives here. That one is re-pointed on the
    /// revision it was read at, because an endpoint whose claim can only ever be
    /// refused is an endpoint no message can get through.
    pub async fn create_conversation(
        &self,
        key: &ConversationKey,
        record: &ConversationRecord,
        ids: &impl NowV7,
    ) -> Result<EndpointBinding, ChannelStoreError> {
        let id = ConversationId::generate(ids);
        let conversation = serde_json::to_vec(record)?;
        let binding = serde_json::to_vec(&id)?;

        self.conversations.put(id.as_str(), conversation.into()).await?;

        let taken = match self.bindings.create(key.kv_key(), binding.clone().into()).await {
            Ok(_) => return Ok(EndpointBinding::Created(id)),
            Err(taken) if is_create_key_already_exists(&taken) => taken,
            Err(source) => return Err(self.unwind(key, id, source.into()).await),
        };

        // Reading the claim that won unwinds the record written above when it
        // fails, for the same reason the write failures do: the id is minted per
        // attempt, so a record left behind by a read that failed is one nothing
        // can ever reach again.
        let (revision, bound) = match self.winning_claim(key).await {
            Ok(winner) => winner,
            Err(source) => return Err(self.unwind(key, id, source).await),
        };

        if let Some((bound_id, bound_record)) = bound {
            return match self.conversations.delete(id.as_str()).await {
                Ok(()) => Ok(EndpointBinding::AlreadyBound(bound_id, bound_record)),
                Err(cleanup) => Err(ChannelStoreError::OrphanedConversation {
                    conversation_key: key.kv_key(),
                    conversation: id,
                    bind_error: taken.into(),
                    source: cleanup,
                }),
            };
        }

        info!(
            conversation_key = %key,
            conversation = %id,
            "The endpoint's claim leads to no conversation record; taking it over"
        );
        match self.bindings.update(key.kv_key(), binding.into(), revision).await {
            Ok(_) => Ok(EndpointBinding::Created(id)),
            Err(source) => Err(self.unwind(key, id, source.into()).await),
        }
    }

    /// The revision the endpoint's claim was read at, and the conversation that
    /// claim leads to. One read answers both, because neither answer is usable
    /// without the other: a claim is only worth yielding to when it leads to a
    /// conversation, and replacing one that leads nowhere is only safe against
    /// the revision it was read at.
    ///
    /// The claim is read as an entry rather than a value for that revision. A
    /// claim that is gone by the time it is read comes back as revision zero,
    /// which the server honours only while the key is still absent, so the race
    /// that emptied it cannot be lost twice.
    async fn winning_claim(
        &self,
        key: &ConversationKey,
    ) -> Result<(u64, Option<(ConversationId, ConversationRecord)>), ReserveEndpointError> {
        let claimed = self.bindings.entry(key.kv_key()).await?;
        let revision = claimed.as_ref().map_or(0, |claim| claim.revision);
        let bound = self.bound_conversation(claimed.map(|claim| claim.value)).await?;
        Ok((revision, bound))
    }

    /// Take back the record this call wrote, so a reservation that never
    /// happened leaves nothing behind. `refused` travels into the error because
    /// a rollback that fails too leaves the record for an operator to sweep, and
    /// both causes are what makes that actionable.
    async fn unwind(
        &self,
        key: &ConversationKey,
        conversation: ConversationId,
        refused: ReserveEndpointError,
    ) -> ChannelStoreError {
        match self.conversations.delete(conversation.as_str()).await {
            Ok(()) => ChannelStoreError::BindEndpoint {
                conversation_key: key.kv_key(),
                conversation,
                source: refused,
            },
            Err(source) => ChannelStoreError::OrphanedConversation {
                conversation_key: key.kv_key(),
                conversation,
                bind_error: refused,
                source,
            },
        }
    }

    /// The thread conversations last active before `idle_since` (Unix
    /// seconds). Only threads: a chat's own conversation is one per chat and
    /// bounded by the chats there are, where threads accumulate one per
    /// conversation ever started. An entry that cannot be read is logged and
    /// skipped, so one bad record cannot stop every sweep after it.
    pub async fn idle_threads(&self, idle_since: i64) -> Result<Vec<IdleThread>, ChannelStoreError> {
        let keys: Vec<String> = self
            .bindings
            .keys()
            .await
            .map_err(ChannelStoreError::ListBindings)?
            .try_filter(|key| std::future::ready(ConversationKey::is_thread_kv_key(key)))
            .try_collect()
            .await
            .map_err(ChannelStoreError::ReadBindingKey)?;
        let mut idle = Vec::new();
        for binding in keys {
            match self.idle_thread(binding.clone(), idle_since).await {
                Ok(Some(thread)) => idle.push(thread),
                Ok(None) => {}
                Err(e) => warn!(error = %e, binding, "Skipping a thread binding that could not be read"),
            }
        }
        Ok(idle)
    }

    async fn idle_thread(&self, binding: String, idle_since: i64) -> Result<Option<IdleThread>, ChannelStoreError> {
        let Some(bound) = live(self.bindings.entry(&binding).await?) else {
            return Ok(None);
        };
        let id: ConversationId = serde_json::from_slice(&bound.value)?;
        let Some(entry) = live(self.conversations.entry(id.as_str()).await?) else {
            return Ok(None);
        };
        let record: ConversationRecord = serde_json::from_slice(&entry.value)?;
        Ok((record.last_activity_at < idle_since).then_some(IdleThread {
            binding,
            binding_revision: bound.revision,
            id,
            record_revision: entry.revision,
            record,
        }))
    }

    /// Forget an idle thread's conversation: its record, then its binding.
    ///
    /// The record goes only at the revision it was found idle at, and a turn
    /// marks its record active ([`mark_active`](Self::mark_active)) before it
    /// prompts, so a thread a turn reached first is left alone, and a turn
    /// that reaches it after finds it gone and starts afresh. Purged rather
    /// than deleted, so no history of a forgotten thread is kept. The binding
    /// goes at its own revision; one re-pointed meanwhile is a new
    /// conversation's, and stays.
    pub async fn forget_thread(&self, idle: &IdleThread) -> Result<ForgetOutcome, ChannelStoreError> {
        match self
            .conversations
            .purge_expect_revision(idle.id.as_str(), Some(idle.record_revision))
            .await
        {
            Ok(()) => {}
            Err(e) if e.kind() == jetstream::kv::UpdateErrorKind::WrongLastRevision => {
                return Ok(ForgetOutcome::Revived);
            }
            Err(e) => return Err(ChannelStoreError::Forget(e)),
        }
        match self
            .bindings
            .purge_expect_revision(&idle.binding, Some(idle.binding_revision))
            .await
        {
            Ok(()) => {}
            Err(e) if e.kind() == jetstream::kv::UpdateErrorKind::WrongLastRevision => {}
            // The record is gone, so nothing routes through this binding any
            // more; a lookup reads it as unbound and the next message reclaims
            // it. Logged, not failed: the thread is forgotten either way.
            Err(e) => {
                warn!(error = %e, binding = idle.binding, "Failed to purge a forgotten thread's binding")
            }
        }
        Ok(ForgetOutcome::Forgotten)
    }

    /// Mark a thread's conversation active before a turn prompts it, at the
    /// revision it was read at. A record an idle sweep has already taken, or
    /// is taking, is reported [`Activity::Gone`] rather than written back:
    /// writing it would leave a record no binding leads to.
    pub async fn mark_active(
        &self,
        id: &ConversationId,
        record: &mut ConversationRecord,
        now: i64,
    ) -> Result<Activity, ChannelStoreError> {
        // A purged record still reads back as an entry: its purge marker.
        let Some(entry) = live(self.conversations.entry(id.as_str()).await?) else {
            return Ok(Activity::Gone);
        };
        record.last_activity_at = now;
        match self
            .conversations
            .update(id.as_str(), serde_json::to_vec(record)?.into(), entry.revision)
            .await
        {
            Ok(_) => Ok(Activity::Marked),
            Err(e) if e.kind() == jetstream::kv::UpdateErrorKind::WrongLastRevision => Ok(Activity::Gone),
            Err(e) => Err(ChannelStoreError::MarkActive(e)),
        }
    }

    /// Record how fetching one attachment ended, keyed by the account that
    /// received it and its handle ([`PlatformRef::kv_key`]): a handle means
    /// nothing to any other account.
    ///
    /// A failure is recorded only where nothing is yet, so an attempt that gave
    /// up never takes back a file another attempt stored.
    pub async fn record_media(
        &self,
        endpoint: &Endpoint,
        attachment: &PlatformRef,
        record: &MediaRecord,
    ) -> Result<MediaWrite, ChannelStoreError> {
        let key = attachment.kv_key(endpoint);
        let value = serde_json::to_vec(record)?.into();
        match record {
            MediaRecord::Ready { .. } => {
                self.media.put(key, value).await?;
            }
            MediaRecord::Failed { .. } => match self.media.create(key, value).await {
                Ok(_) => {}
                Err(e) if is_create_key_already_exists(&e) => return Ok(MediaWrite::AlreadyRecorded),
                Err(e) => return Err(ChannelStoreError::RecordFailure(e)),
            },
        }
        Ok(MediaWrite::Written)
    }

    /// Whether an attachment's outcome is recorded yet, without waiting.
    pub async fn media_recorded(
        &self,
        endpoint: &Endpoint,
        attachment: &PlatformRef,
    ) -> Result<bool, ChannelStoreError> {
        Ok(self.media.get(attachment.kv_key(endpoint)).await?.is_some())
    }

    /// Wait up to `deadline` for an attachment's outcome. The watch starts from
    /// the key's current value, so an outcome recorded before the wait began is
    /// seen at once and one recorded during it as it lands; finding nothing is
    /// where waiting starts, not a failure. Nothing by the deadline is
    /// [`MediaOutcome::Unavailable`], which the deadline alone decides, so a
    /// downloader that never writes cannot keep a reader waiting, and a watch
    /// that breaks is replaced rather than taken for an absence.
    pub async fn await_media(
        &self,
        endpoint: &Endpoint,
        attachment: &PlatformRef,
        deadline: Duration,
    ) -> Result<MediaOutcome, ChannelStoreError> {
        let key = attachment.kv_key(endpoint);
        // Most reads come after the download: one get answers them without a
        // watch. The watch replays history, so a record written in between, or
        // between one watch and the next, is still seen.
        let recorded = tokio::time::timeout(deadline, async {
            match self.media.get(&key).await? {
                Some(value) => Ok::<_, ChannelStoreError>(value),
                None => Ok(first_put(|| self.media.watch_with_history(&key)).await),
            }
        });
        match recorded.await {
            Ok(value) => Ok(MediaOutcome::Recorded(serde_json::from_slice(&value?)?)),
            Err(_) => Ok(MediaOutcome::Unavailable),
        }
    }

    /// Update a conversation record in place (session replacement, activity).
    pub async fn update_conversation(
        &self,
        id: &ConversationId,
        record: &ConversationRecord,
    ) -> Result<(), ChannelStoreError> {
        self.conversations
            .put(id.as_str(), serde_json::to_vec(record)?.into())
            .await?;
        Ok(())
    }
}

/// The first value any watch `open` opens delivers, opening another each time
/// one ends or fails. It never gives up: its caller's deadline does.
async fn first_put<W>(open: impl AsyncFn() -> Result<W, jetstream::kv::WatchError>) -> Bytes
where
    W: Stream<Item = Result<jetstream::kv::Entry, jetstream::kv::WatcherError>> + Unpin,
{
    loop {
        match open().await {
            Ok(mut watch) => loop {
                match watch.try_next().await {
                    Ok(Some(entry)) if entry.operation == jetstream::kv::Operation::Put => return entry.value,
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        warn!(error = %e, "A watch for an attachment's outcome failed; watching again");
                        break;
                    }
                }
            },
            Err(e) => warn!(error = %e, "Failed to watch for an attachment's outcome; trying again"),
        }
        tokio::time::sleep(REWATCH_PAUSE).await;
    }
}
