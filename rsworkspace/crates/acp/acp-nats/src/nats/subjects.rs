//! Every ACP subject the bridge publishes to or subscribes on (ADR#0055).
//!
//! One line per subject: its fields, its format, and the stream that captures
//! it. The bridge itself addresses most messages by their method
//! ([`GlobalAgentMethod`], [`SessionAgentMethod`], [`ClientMethod`]), whose
//! subjects the tests hold equal to these.
//!
//! [`GlobalAgentMethod`]: crate::nats::GlobalAgentMethod
//! [`SessionAgentMethod`]: crate::nats::SessionAgentMethod
//! [`ClientMethod`]: crate::nats::ClientMethod

mod acp_subject_namespace;
mod stream;

pub(crate) use acp_subject_namespace::AcpSubjectNamespace;

pub use stream::{AcpStream, StreamAssignment, retired_stream_names};

use crate::acp_prefix::AcpPrefix;

/// Declares subject types, one per row: `Name(fields) = "format", stream;`.
/// The format's first `{}` is the prefix, then each field in order.
macro_rules! subjects {
    ($($name:ident($($field:ident: $ty:ty),*) = $fmt:literal, $stream:expr;)*) => {$(
        #[derive(Debug)]
        pub struct $name {
            prefix: AcpPrefix,
            $($field: $ty,)*
        }

        impl $name {
            pub fn new(prefix: &AcpPrefix $(, $field: &$ty)*) -> Self {
                Self { prefix: prefix.clone() $(, $field: $field.clone())* }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, $fmt, self.prefix.as_str() $(, self.$field.as_str())*)
            }
        }

        impl async_nats::subject::ToSubject for $name {
            fn to_subject(&self) -> async_nats::subject::Subject {
                async_nats::subject::Subject::from(self.to_string().as_str())
            }
        }

        impl StreamAssignment for $name {
            const STREAM: Option<AcpStream> = $stream;
        }
    )*};
}

pub mod client_ops;
pub mod commands;
pub mod global;
pub mod responses;
pub mod subscriptions;

#[cfg(test)]
mod conformance_tests;
#[cfg(test)]
mod tests;
