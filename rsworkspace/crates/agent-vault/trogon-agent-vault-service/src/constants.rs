//! Names the service publishes under: the events stream, the subject
//! prefixes, and the request/reply endpoints.

use std::num::NonZeroU32;
use std::time::Duration;

use trogon_decider_runtime::ConflictRetryLimit;

pub const OPENBAO_ADDR: &str = "OPENBAO_ADDR";
pub const OPENBAO_TOKEN: &str = "OPENBAO_TOKEN";
pub const OPENBAO_ALLOW_PLAINTEXT: &str = "OPENBAO_ALLOW_PLAINTEXT";

/// JetStream stream that holds every Agent Vault event.
pub const EVENTS_STREAM: &str = "AGENT_VAULT_EVENTS";
/// Subjects the events stream captures.
pub const EVENTS_SUBJECTS: &str = "agent_vault.events.>";
/// Subject prefix of the vault stream, one subject per vault.
pub const VAULT_SUBJECT_PREFIX: &str = "agent_vault.events.vault.";
/// Subject prefix of the item stream, one subject per item.
pub const ITEM_SUBJECT_PREFIX: &str = "agent_vault.events.item.";
/// Subject prefix of the grant stream, one subject per grant.
pub const GRANT_SUBJECT_PREFIX: &str = "agent_vault.events.grant.";
/// Subject prefix of the attempt stream, one subject per attempt.
pub const ATTEMPT_SUBJECT_PREFIX: &str = "agent_vault.events.attempt.";

/// First token of every request subject: `agent_vault.{kind}.{id}.{service}.{method}`.
pub const REQUEST_SUBJECT_PREFIX: &str = "agent_vault";
/// The protobuf service both endpoints belong to.
pub const SERVICE_NAME: &str = "AgentVaultService";
/// The command endpoint: one `AgentVaultRequest`, answered by `AgentVaultAccepted`.
pub const EXECUTE_METHOD_NAME: &str = "Execute";
/// The query endpoint: one `AgentVaultQuery`, answered by `AgentVaultQueryReply`.
pub const QUERY_METHOD_NAME: &str = "Query";
/// Queue group the service instances share, so one instance answers each request.
pub const QUEUE_GROUP: &str = "agent-vault-service";

/// The `ErrorInfo.domain` of a refusal.
pub use trogon_agent_vault_domain::constants::AGENT_VAULT_ERROR_DOMAIN as ERROR_DOMAIN;

pub const MAX_IN_FLIGHT_REQUESTS: usize = 64;
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(10);
pub const MAX_ERROR_TEXT_BYTES: usize = 1024;
pub const ERROR_TEXT_TRUNCATION_MARK: &str = "...";
pub const EVENTS_DUPLICATE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How often a vault command re-decides after losing an append race.
pub const CONFLICT_RETRIES: ConflictRetryLimit = match NonZeroU32::new(3) {
    Some(limit) => ConflictRetryLimit::new(limit),
    None => unreachable!(),
};

/// How long a reserved admission may wait for its item stream's reserve event
/// before the sweep releases it.
pub const ADMISSION_GRACE: Duration = Duration::from_secs(30);
/// How often the processors poll the projection for work.
pub const PROCESSOR_TICK: Duration = Duration::from_millis(250);

/// Subject tree every event subject lives under, without the trailing dot.
pub const EVENT_SUBJECT_ROOT: &str = "agent_vault.events";
/// Key-value bucket the event store is opened with for decider snapshots. The
/// store builder requires one. No decider here takes snapshots: each stream
/// (one vault, item, grant or attempt) holds a handful of events, so replaying
/// it costs less than the snapshot's extra read, write and invalidation.
pub const SNAPSHOT_BUCKET: &str = "AGENT_VAULT_SNAPSHOTS";
/// Key-value bucket that holds the mutable personal data of items, one JSON
/// document per profile id.
pub const PROFILE_BUCKET: &str = "AGENT_VAULT_PROFILES";

/// Key-value bucket the policy plane keeps project memberships in, one key per
/// `{hex(project)}.{hex(principal)}`. The service only reads it.
pub const PROJECT_MEMBERSHIP_BUCKET: &str = "PROJECT_MEMBERSHIPS";
/// The value of a membership key that makes its principal a project administrator.
pub const PROJECT_ADMINISTRATOR_ROLE: &str = "administrator";

/// Key-value bucket that holds the saved projection and its checkpoint, so a
/// restarted process resumes from the checkpoint instead of the first event.
pub const PROJECTION_BUCKET: &str = "AGENT_VAULT_PROJECTION";
/// The one key of [`PROJECTION_BUCKET`]: a single value, so the read models and
/// the checkpoint they were built at change together in one atomic write.
pub const PROJECTION_KEY: &str = "projection";
/// The format of the saved projection. A value of another format is ignored
/// and the projection is rebuilt from the first event.
pub const PROJECTION_FORMAT_VERSION: u32 = 2;
/// How many events a catch-up applies before the projection is saved again.
pub const PROJECTION_SAVE_EVERY: usize = 200;

/// How long a NATS processor waits for its worker's reply.
pub const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// The subject the sandbox side answers binding requests on.
pub const SANDBOX_BIND_SUBJECT: &str = "agent_vault.processor.sandbox_binding.Bind";
/// The subject a trusted-fill worker answers on.
pub const TRUSTED_FILL_SUBJECT: &str = "agent_vault.processor.trusted_fill.Execute";
/// How long a claim held by another instance may stay without an outcome.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(60);
pub const DEFAULT_HISTORY_PAGE: usize = 50;
pub const MAX_HISTORY_PAGE: usize = 200;
pub const OWNER: &str = "agent-vault";
pub const REF_PREFIX: &str = "vault-item/";
pub const DESTROY_REASON: &str = "agent vault item destroyed";
pub const SERVICE_PRINCIPAL: &str = "agent-vault-service";
