//! Token-safe host and Rex entity identifiers.
//!
//! Host, session, window, and block keys occupy one NATS token. They are
//! graphic ASCII, never `.`, `*`, or `>`, and capped at the 64 bytes the
//! subject contract allows for a verbatim entity id.

use std::fmt;

use trogon_nats::NatsToken;

pub use crate::constants::MAX_ENTITY_TOKEN_BYTES;

use super::SubjectError;

macro_rules! entity_token {
    ($name:ident, $kind:literal) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(NatsToken);

        impl $name {
            pub fn new(value: impl AsRef<str>) -> Result<Self, SubjectError> {
                let raw = value.as_ref();
                let token = NatsToken::new(raw).map_err(|source| SubjectError::InvalidToken { kind: $kind, source })?;
                if token.as_str().len() > MAX_ENTITY_TOKEN_BYTES {
                    return Err(SubjectError::TokenTooLong {
                        kind: $kind,
                        len: token.as_str().len(),
                        max: MAX_ENTITY_TOKEN_BYTES,
                    });
                }
                Ok(Self(token))
            }

            pub fn as_str(&self) -> &str {
                self.0.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl TryFrom<&str> for $name {
            type Error = SubjectError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }
    };
}

entity_token!(HostAlias, "host");
entity_token!(SessionKey, "session");
entity_token!(WindowKey, "window");
entity_token!(BlockKey, "block");
