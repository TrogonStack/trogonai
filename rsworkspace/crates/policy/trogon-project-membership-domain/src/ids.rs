use std::fmt;

use trogonai_proto::project_memberships::{projects_v1alpha1, v1alpha1};

/// Longest id carried as text.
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
    #[error("{field} is longer than {ID_MAX_LEN} characters")]
    TooLong { field: &'static str },
    #[error("{field} cannot contain control characters")]
    ContainsControlCharacter { field: &'static str },
}

fn bounded(field: &'static str, raw: impl Into<String>) -> Result<String, IdError> {
    let raw = raw.into();
    if raw.is_empty() {
        return Err(IdError::Empty { field });
    }
    if raw.chars().count() > ID_MAX_LEN {
        return Err(IdError::TooLong { field });
    }
    if raw.chars().any(char::is_control) {
        return Err(IdError::ContainsControlCharacter { field });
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
                bounded($field, raw).map(Self)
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
    /// The project whose membership a stream holds.
    ProjectId,
    projects_v1alpha1::ProjectId,
    "project_id"
);
text_id!(
    /// The principal that holds, or is granted, a role.
    PrincipalId,
    v1alpha1::PrincipalId,
    "principal_id"
);
