use crate::conversation::{ConversationId, ConversationRecord};
use crate::conversation_key::ConversationKey;
use crate::endpoint::{Endpoint, PrincipalId};
use crate::event::MessageRef;
use async_nats::jetstream;
use serde::{Deserialize, Serialize};
use tracing::info;
use trogon_nats::jetstream::{
    is_create_key_already_exists, is_create_key_value_already_exists, is_get_key_value_not_found,
};
use trogon_std::NowV7;

mod constants;
#[cfg(test)]
mod tests;

use constants::HANDLED_RETENTION;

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
    Forget(#[source] async_nats::jetstream::kv::DeleteError),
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

/// A binding key of an endpoint's three tokens plus a thread's.
const THREAD_KEY_TOKENS: usize = 4;

/// A thread's conversation found idle, as [`ChannelStore::forget_thread`]
/// needs it: where it is bound and at which revision, and what it holds.
#[derive(Debug, Clone)]
pub struct IdleThread {
    binding: String,
    revision: u64,
    pub id: ConversationId,
    pub record: ConversationRecord,
}

impl IdleThread {
    /// The thread's binding key, for logs.
    pub fn binding(&self) -> &str {
        &self.binding
    }
}

/// What [`ChannelStore::forget_thread`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forgotten {
    /// The binding and the record are gone.
    Forgotten,
    /// The thread changed after it was found idle, so it was left as it is.
    Revived,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrincipalRecord {
    pub display_name: Option<String>,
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
fn handled_bucket(bucket: String) -> jetstream::kv::Config {
    jetstream::kv::Config {
        bucket,
        history: 1,
        max_age: HANDLED_RETENTION,
        storage: jetstream::stream::StorageType::File,
        ..Default::default()
    }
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
            handled: ensure_bucket(js, handled_bucket(format!("channel_handled_{prefix}"))).await?,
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
    /// conversation ever started. A thread's binding key is its endpoint's
    /// three tokens plus the thread's, which is how one is told apart.
    pub async fn idle_threads(&self, idle_since: i64) -> Result<Vec<IdleThread>, ChannelStoreError> {
        use futures::TryStreamExt as _;
        let keys: Vec<String> = self
            .bindings
            .keys()
            .await
            .map_err(ChannelStoreError::ListBindings)?
            .try_collect()
            .await
            .map_err(ChannelStoreError::ReadBindingKey)?;
        let mut idle = Vec::new();
        for binding in keys
            .into_iter()
            .filter(|key| key.split('.').count() == THREAD_KEY_TOKENS)
        {
            let Some(entry) = self.bindings.entry(&binding).await? else {
                continue;
            };
            let revision = entry.revision;
            let Some((id, record)) = self.bound_conversation(Some(entry.value)).await? else {
                continue;
            };
            if record.last_activity_at < idle_since {
                idle.push(IdleThread {
                    binding,
                    revision,
                    id,
                    record,
                });
            }
        }
        Ok(idle)
    }

    /// Forget an idle thread's conversation: its binding, then its record. The
    /// binding goes only at the revision it was found at, so a thread that
    /// came back to life meanwhile (rebound, or a new conversation claimed it)
    /// is left alone. Whatever comes next in that thread starts afresh.
    pub async fn forget_thread(&self, idle: &IdleThread) -> Result<Forgotten, ChannelStoreError> {
        if self
            .bindings
            .delete_expect_revision(&idle.binding, Some(idle.revision))
            .await
            .is_err()
        {
            // Changed since it was found idle, or already gone: either way it
            // is not this sweep's to forget.
            return Ok(Forgotten::Revived);
        }
        self.conversations
            .delete(idle.id.as_str())
            .await
            .map_err(ChannelStoreError::Forget)?;
        Ok(Forgotten::Forgotten)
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
