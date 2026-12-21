//! Crate-wide constants.

use std::num::NonZeroU64;

use trogon_decider::SnapshotCadence;
use uuid::Uuid;

/// Namespace of every derived `VaultId` and `GrantId` (ADR#0116, section 3).
///
/// Fixed forever: changing it would give every existing vault and grant a new
/// id, so each owner would get a second vault and each live grant would be
/// granted again on an empty stream.
pub const AGENT_VAULT_ID_NAMESPACE: Uuid = Uuid::from_bytes(*b"trogonai-agentv1");

/// The reason space Agent Vault owns, as `ErrorInfo.domain` next to each
/// error's `reason_code()`. The proto package of the events.
pub const AGENT_VAULT_ERROR_DOMAIN: &str = "trogonai.agent_vault.v1alpha1";

const COMMAND_SNAPSHOT_EVERY: NonZeroU64 = NonZeroU64::new(32).unwrap();

/// Cadence every Agent Vault command declares.
pub const COMMAND_SNAPSHOT_CADENCE: SnapshotCadence = SnapshotCadence::EveryEvents(COMMAND_SNAPSHOT_EVERY);

/// Longest id carried as text (project, principal, agent, session, profile).
pub(crate) const ID_MAX_LEN: usize = 128;
/// Longest website host, per RFC 1035.
pub(crate) const WEBSITE_MAX_LEN: usize = 253;
/// Longest origin, `scheme://host:port`.
pub(crate) const ORIGIN_MAX_LEN: usize = 300;
/// Most websites one login may name.
pub const MAX_WEBSITES: usize = 32;
pub(crate) const VARIABLE_NAME_MAX_LEN: usize = 128;
pub(crate) const LABEL_MAX_LEN: usize = 128;
pub(crate) const USAGE_HINT_MAX_LEN: usize = 1024;
pub(crate) const REF_MAX_LEN: usize = 512;
pub(crate) const LAST_FOUR_LEN: usize = 4;
/// UUID version of a minted `ItemId` and `AttemptId`.
pub(crate) const UUID_V7: usize = 7;
/// UUID version of a derived `VaultId` and `GrantId`.
pub(crate) const UUID_V5: usize = 5;
pub(crate) const CARD_EXPIRY_MIN_YEAR: u32 = 2000;
pub(crate) const CARD_EXPIRY_MAX_YEAR: u32 = 2200;
