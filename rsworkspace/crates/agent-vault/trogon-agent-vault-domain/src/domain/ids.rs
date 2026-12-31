//! Identity value objects. Text ids are opaque bounded strings; UUID ids check
//! their version, which tells a derived id (v5) from a minted one (v7).

use std::fmt;

use trogonai_proto::agent_vault::types_v1alpha1 as types;
use uuid::Uuid;

use super::UseKind;
use super::text::{TextFieldError, bounded_text};
use crate::constants::{AGENT_VAULT_ID_NAMESPACE, ID_MAX_LEN, UUID_V5, UUID_V7};

/// Why a UUID id was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UuidIdError {
    #[error("{field} '{raw}' is not a UUID")]
    NotUuid { field: &'static str, raw: String },
    #[error("{field} '{raw}' is not a version {expected} UUID")]
    WrongVersion {
        field: &'static str,
        expected: usize,
        raw: String,
    },
}

macro_rules! text_id {
    ($(#[$meta:meta])* $name:ident, $proto:ident, $field:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl Into<String>) -> Result<Self, TextFieldError> {
                bounded_text($field, raw, ID_MAX_LEN).map(Self)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn to_proto(&self) -> types::$proto {
                types::$proto { value: self.0.clone() }
            }

            /// Whether `proto` names this same id.
            pub fn matches(&self, proto: &types::$proto) -> bool {
                proto.value == self.0
            }
        }

        impl TryFrom<&types::$proto> for $name {
            type Error = TextFieldError;

            fn try_from(value: &types::$proto) -> Result<Self, Self::Error> {
                Self::parse(value.value.clone())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

text_id!(
    /// The custody project a vault belongs to.
    ProjectId,
    ProjectId,
    "project_id"
);
text_id!(
    /// A person who owns a vault, or the project administrator acting on one.
    PrincipalId,
    PrincipalId,
    "principal_id"
);
text_id!(
    /// An agent that may be granted use of an item.
    AgentId,
    AgentId,
    "agent_id"
);
text_id!(
    /// The agent session requesting a use.
    SessionId,
    SessionId,
    "session_id"
);
text_id!(
    /// Names the mutable profile row that holds an item's PII. The vault never
    /// holds the profile's field values.
    ProfileId,
    ProfileId,
    "profile_id"
);

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident, $proto:ident, $field:literal, $prefix:literal, $version:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name {
            uuid: Uuid,
            text: String,
        }

        impl $name {
            /// Parses an id carried by a command or an event.
            pub fn parse(raw: &str) -> Result<Self, UuidIdError> {
                let uuid_raw = raw
                    .strip_prefix(concat!($prefix, "_"))
                    .ok_or_else(|| UuidIdError::NotUuid {
                        field: $field,
                        raw: raw.to_string(),
                    })?;
                let uuid = Uuid::parse_str(uuid_raw).map_err(|_| UuidIdError::NotUuid {
                    field: $field,
                    raw: raw.to_string(),
                })?;
                Self::from_uuid(uuid)
            }

            /// Wraps a UUID, refusing the wrong version.
            pub fn from_uuid(uuid: Uuid) -> Result<Self, UuidIdError> {
                if uuid.get_version_num() != $version {
                    return Err(UuidIdError::WrongVersion {
                        field: $field,
                        expected: $version,
                        raw: format!(concat!($prefix, "_{}"), uuid.hyphenated()),
                    });
                }
                Ok(Self::unchecked(uuid))
            }

            fn unchecked(uuid: Uuid) -> Self {
                Self {
                    uuid,
                    text: format!(concat!($prefix, "_{}"), uuid.hyphenated()),
                }
            }

            pub fn as_uuid(&self) -> &Uuid {
                &self.uuid
            }

            pub fn as_str(&self) -> &str {
                &self.text
            }

            /// Returns the typed object id.
            pub fn object_id(&self) -> String {
                self.text.clone()
            }

            pub fn to_proto(&self) -> types::$proto {
                types::$proto { value: self.text.clone() }
            }

            /// Whether `proto` names this same id.
            pub fn matches(&self, proto: &types::$proto) -> bool {
                Self::parse(&proto.value).is_ok_and(|id| id == *self)
            }
        }

        impl TryFrom<&types::$proto> for $name {
            type Error = UuidIdError;

            fn try_from(value: &types::$proto) -> Result<Self, Self::Error> {
                Self::parse(&value.value)
            }
        }

        impl std::str::FromStr for $name {
            type Err = UuidIdError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::parse(value)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = UuidIdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::parse(value)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.text
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.text)
            }
        }
    };
}

uuid_id!(
    /// Names one `AgentVault` stream: a UUIDv5 of the project and the owner, so
    /// "one vault per owner and project" is the stream itself (ADR#0119, section 3).
    VaultId,
    VaultId,
    "vault_id",
    "vlt",
    UUID_V5
);
uuid_id!(
    /// Names one `VaultItem` stream. Minted as a UUIDv7 by the service; the
    /// domain never reads a clock.
    ItemId,
    ItemId,
    "item_id",
    "itm",
    UUID_V7
);
uuid_id!(
    /// Names one `VaultUseGrant` stream: a UUIDv5 of the item, the agent and the
    /// use kind, so a second grant of a live grant lands on the same stream.
    GrantId,
    GrantId,
    "grant_id",
    "grt",
    UUID_V5
);
uuid_id!(
    /// Names one `VaultUseAttempt` stream. Minted as a UUIDv7 by the service.
    AttemptId,
    AttemptId,
    "attempt_id",
    "att",
    UUID_V7
);

impl VaultId {
    /// The rule `for_owner` applies.
    pub const IDENTITY_VERSION: types::VaultIdentityVersion = types::VaultIdentityVersion::VAULT_IDENTITY_VERSION_V1;

    /// Derives the vault of `owner` in `project`.
    pub fn for_owner(project: &ProjectId, owner: &PrincipalId) -> Self {
        let mut name = Vec::new();
        write_field(&mut name, b"vault");
        write_field(&mut name, project.as_str().as_bytes());
        write_field(&mut name, owner.as_str().as_bytes());
        Self::unchecked(Uuid::new_v5(&AGENT_VAULT_ID_NAMESPACE, &name))
    }
}

impl GrantId {
    /// The rule `for_use` applies.
    pub const IDENTITY_VERSION: types::GrantIdentityVersion = types::GrantIdentityVersion::GRANT_IDENTITY_VERSION_V1;

    /// Derives the grant of `use_kind` on `item` to `agent`.
    pub fn for_use(item: &ItemId, agent: &AgentId, use_kind: UseKind) -> Self {
        let mut name = Vec::new();
        write_field(&mut name, b"grant");
        write_field(&mut name, item.as_str().as_bytes());
        write_field(&mut name, agent.as_str().as_bytes());
        write_field(&mut name, use_kind.as_str().as_bytes());
        Self::unchecked(Uuid::new_v5(&AGENT_VAULT_ID_NAMESPACE, &name))
    }
}

/// Appends `field` after its length, so adjacent fields cannot run together
/// into the same name.
fn write_field(canonical: &mut Vec<u8>, field: &[u8]) {
    canonical.extend_from_slice(&(field.len() as u64).to_be_bytes());
    canonical.extend_from_slice(field);
}
