use std::fmt;

use trogonai_proto::hierarchy_agent_placements::{agents_v1alpha1, hierarchy_v1alpha1, projects_v1alpha1};

/// Longest id carried as text (matches placement CEL bounds).
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the identifier bound is private to these value objects"
    )
)]
const ID_MAX_LEN: usize = 128;

/// Why an id was refused. Never echoes the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("{field} cannot be empty")]
    Empty { field: &'static str },
    #[error("{field} is longer than {ID_MAX_LEN} bytes")]
    TooLong { field: &'static str },
    #[error("{field} cannot contain leading or trailing whitespace")]
    NotTrimmed { field: &'static str },
    #[error("{field} cannot contain control characters")]
    ContainsControlCharacter { field: &'static str },
    #[error("{field} cannot contain NATS wildcards")]
    ContainsWildcard { field: &'static str },
}

/// Exact placement id text: nonempty, trimmed, at most 128 bytes, no control
/// characters and no NATS wildcards (`*` / `>`).
fn exact(field: &'static str, raw: impl Into<String>) -> Result<String, IdError> {
    let raw = raw.into();
    if raw.is_empty() {
        return Err(IdError::Empty { field });
    }
    if raw.trim() != raw {
        return Err(IdError::NotTrimmed { field });
    }
    if raw.len() > ID_MAX_LEN {
        return Err(IdError::TooLong { field });
    }
    if raw.chars().any(char::is_control) {
        return Err(IdError::ContainsControlCharacter { field });
    }
    if raw.contains(['*', '>']) {
        return Err(IdError::ContainsWildcard { field });
    }
    Ok(raw)
}

macro_rules! text_id {
    ($(#[$meta:meta])* $name:ident, $proto:path, $field:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl Into<String>) -> Result<Self, IdError> {
                exact($field, raw).map(Self)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn to_proto(&self) -> $proto {
                $proto { value: self.0.clone() }
            }

            /// Whether `proto` names this same id.
            pub fn matches(&self, proto: &$proto) -> bool {
                proto.value == self.0
            }
        }

        impl TryFrom<&$proto> for $name {
            type Error = IdError;

            fn try_from(value: &$proto) -> Result<Self, Self::Error> {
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
    /// Tenant wall the placement stream lives inside.
    TenantId,
    hierarchy_v1alpha1::NodeId,
    "tenant"
);
text_id!(
    /// The Agent whose current Project affiliation this stream holds.
    AgentId,
    agents_v1alpha1::AgentId,
    "agent_id"
);
text_id!(
    /// The Project the Agent is currently affiliated with, or moving to.
    ProjectId,
    projects_v1alpha1::ProjectId,
    "project_id"
);

/// Stream identity for one Agent placement history: tenant + agent subject tokens.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlacementStreamId {
    tenant: TenantId,
    agent_id: AgentId,
}

impl PlacementStreamId {
    pub fn new(tenant: TenantId, agent_id: AgentId) -> Self {
        Self { tenant, agent_id }
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn agent_id(&self) -> &AgentId {
        &self.agent_id
    }

    /// Lowercase hex of UTF-8 bytes for one id token in a stream subject.
    pub fn hex_token(value: &str) -> String {
        value
            .bytes()
            .fold(String::with_capacity(value.len() * 2), |mut out, byte| {
                use std::fmt::Write as _;
                let _ = write!(out, "{byte:02x}");
                out
            })
    }

    /// Subject token form `{hex(tenant)}.{hex(agent)}` for the placement stream.
    pub fn subject_token(&self) -> String {
        format!(
            "{}.{}",
            Self::hex_token(self.tenant.as_str()),
            Self::hex_token(self.agent_id.as_str())
        )
    }
}

impl fmt::Display for PlacementStreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.subject_token())
    }
}
