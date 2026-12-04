//! What a caller has to say to ask a host to do something.

use std::num::NonZeroU64;

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_permissions::{PromptAnswer, RootUserContext};
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, ProviderId, SessionId, ToolCallId};

use crate::model_contract::ModelCatalogMatch;
use crate::name::OperationId;
use crate::text::RootUserEvidence;
use crate::tool_host::status_publisher::ProgressSink;

/// What a child runs as when its own configuration does not say.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Defaults {
    /// The provider route the child runs on.
    pub provider: ProviderId,
    /// The model to give a child that asked for none.
    pub model: ModelId,
    /// The reasoning effort to give a child that asked for none.
    pub effort: ReasoningEffort,
    /// Whether the host is running in fast mode.
    pub fast_mode: bool,
    /// Premium latency choice inherited from the parent.
    #[serde(with = "portable_service_tier")]
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// The language the conversation is being held in.
    pub conversation_language: ConversationLanguage,
}

/// Resolves a creation-time model override against the host's model catalog.
pub trait ModelOverrideResolver {
    /// Matches `raw_model` against whatever catalog the caller has.
    fn resolve(&self, raw_model: &str) -> ModelCatalogMatch;
}

/// Resolves against a catalog snapshot taken once per call.
///
/// A host wires this over whatever its `CapabilityResolver::catalog_ids`
/// returned at the moment `ExecuteOptions` was built. `None` means the host
/// genuinely has no catalog of its own (a configured-provider route, a
/// fixture), so every override passes through unchecked rather than being
/// rejected against an empty list; this is the only sanctioned way to opt a
/// host out of catalog matching, which is why the field this fills is
/// required rather than `Option`.
pub struct CatalogSnapshotResolver {
    ids: Option<Vec<ModelId>>,
}

impl CatalogSnapshotResolver {
    /// Builds a resolver over `ids`, the catalog read at call time.
    #[must_use]
    pub fn new(ids: Option<Vec<ModelId>>) -> Self {
        Self { ids }
    }

    /// A resolver for a host with no catalog of its own.
    #[must_use]
    pub fn none() -> Self {
        Self { ids: None }
    }
}

impl ModelOverrideResolver for CatalogSnapshotResolver {
    fn resolve(&self, raw_model: &str) -> ModelCatalogMatch {
        match &self.ids {
            Some(ids) => crate::model_contract::match_catalog_model(ids, raw_model),
            None => ModelCatalogMatch::NoCatalog,
        }
    }
}

/// A command the model asked for, and everything the host needs to admit it.
///
/// `'call` is the call these options are for: the progress sink is borrowed
/// from the caller, so it can reach the caller's context without outliving it.
pub struct ExecuteOptions<'call> {
    /// The session whose turn is making the call.
    pub caller_id: SessionId,
    /// The tool call this is, which is what makes a retry the same operation.
    pub invocation_id: ToolCallId,
    /// The mode the calling turn is itself running under.
    ///
    /// A child never ends up with more than this.
    pub parent_permission_mode: PermissionMode,
    /// What the person at the top of the tree was working towards.
    pub root_user_intent_context: Option<RootUserContext>,
    /// What that person actually said, in their own words.
    pub root_user_evidence: Option<RootUserEvidence>,
    /// What a child that configured nothing runs as.
    pub defaults: Defaults,
    /// How much encoded result the caller can carry back.
    pub max_result_bytes: usize,
    /// When the call was made.
    pub timestamp_ms: UnixMillis,
    /// The approval that authorises a relationship change, where one already
    /// answered.
    pub relationship_approval_id: Option<OperationId>,
    /// The epoch a caller already holds, where it is retrying under one.
    pub identity_epoch: Option<NonZeroU64>,
    /// Where live child metrics are published while managed work runs.
    pub progress: Option<&'call dyn ProgressSink>,
    /// Resolves a creation-time model override against the model catalog,
    /// where the host has one.
    ///
    /// Required rather than `Option`, so a host cannot silently forget to
    /// wire one: a host with no catalog of its own supplies
    /// [`CatalogSnapshotResolver::none`] rather than omitting the field.
    pub model_override_resolver: Box<dyn ModelOverrideResolver>,
}

impl Clone for ExecuteOptions<'_> {
    fn clone(&self) -> Self {
        Self {
            caller_id: self.caller_id.clone(),
            invocation_id: self.invocation_id.clone(),
            parent_permission_mode: self.parent_permission_mode,
            root_user_intent_context: self.root_user_intent_context.clone(),
            root_user_evidence: self.root_user_evidence.clone(),
            defaults: self.defaults.clone(),
            max_result_bytes: self.max_result_bytes,
            timestamp_ms: self.timestamp_ms,
            relationship_approval_id: self.relationship_approval_id.clone(),
            identity_epoch: self.identity_epoch,
            progress: None,
            model_override_resolver: Box::new(CatalogSnapshotResolver::none()),
        }
    }
}

impl std::fmt::Debug for ExecuteOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecuteOptions")
            .field("caller_id", &self.caller_id)
            .field("invocation_id", &self.invocation_id)
            .field("parent_permission_mode", &self.parent_permission_mode)
            .field("root_user_intent_context", &self.root_user_intent_context)
            .field("root_user_evidence", &self.root_user_evidence)
            .field("defaults", &self.defaults)
            .field("max_result_bytes", &self.max_result_bytes)
            .field("timestamp_ms", &self.timestamp_ms)
            .field("relationship_approval_id", &self.relationship_approval_id)
            .field("identity_epoch", &self.identity_epoch)
            .field("progress", &self.progress.is_some())
            .finish()
    }
}

/// A message to put on a child's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSendOptions {
    /// The session sending it.
    pub caller_id: SessionId,
    /// The tool call this is.
    pub invocation_id: ToolCallId,
    /// The child it is for.
    pub child_id: SessionId,
    /// What to say to it.
    pub content: String,
    /// When the call was made.
    pub timestamp_ms: UnixMillis,
    /// The epoch a caller already holds, where it is retrying under one.
    pub identity_epoch: Option<NonZeroU64>,
}

/// A command a person asked for directly, rather than through the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanCommandOptions {
    /// The tool call this is.
    pub invocation_id: ToolCallId,
    /// What a child that configured nothing runs as.
    pub defaults: Defaults,
    /// The generation the caller read the record at, where it read one.
    pub expected_generation: Option<u64>,
    /// When the call was made.
    pub timestamp_ms: UnixMillis,
    /// The epoch a caller already holds, where it is retrying under one.
    pub identity_epoch: Option<NonZeroU64>,
}

/// An answer to a permission a child stopped for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResolveOptions {
    /// Which request is being answered.
    pub request_id: OperationId,
    /// The child that asked.
    pub child_id: SessionId,
    /// What the answer was.
    pub decision: PromptAnswer,
    /// What the person said about it, where they said anything.
    pub feedback: Option<String>,
    /// When the answer was given.
    pub timestamp_ms: UnixMillis,
}

mod portable_service_tier;
