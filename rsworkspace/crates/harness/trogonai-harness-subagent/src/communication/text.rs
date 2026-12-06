//! The kinds of text this boundary carries, each with the bound it is held to.

use std::fmt;

use crate::limits::{MAX_ADMISSION_ITEM_BYTES, MAX_OPERATION_ID_BYTES};
use crate::validation::within_bounded_text;

use super::{MAX_APPROVAL_PROJECTION_BYTES, MAX_DELIVERY_CONTENT_BYTES};

/// Text this boundary will not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("that is not text this boundary carries")]
pub struct NotBoundedTextError;

/// The former name of [`NotBoundedTextError`].
pub type NotBoundedText = NotBoundedTextError;

macro_rules! bounded {
    ($name:ident, $bound:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// The longest this may be.
            pub const MAX_BYTES: usize = $bound;

            /// Reads text as this.
            ///
            /// # Errors
            ///
            /// [`NotBoundedTextError`] when it is empty, longer than
            /// [`Self::MAX_BYTES`], or carries a NUL.
            pub fn new(text: impl Into<String>) -> Result<Self, NotBoundedTextError> {
                let text = text.into();
                if within_bounded_text(&text, Self::MAX_BYTES) {
                    Ok(Self(text))
                } else {
                    Err(NotBoundedTextError)
                }
            }

            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The owned text.
            #[must_use]
            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

bounded!(
    DeliveryContent,
    MAX_DELIVERY_CONTENT_BYTES,
    "What a child said, or what it is asking somebody to allow."
);

bounded!(
    ApprovalProjection,
    MAX_APPROVAL_PROJECTION_BYTES,
    "A rendering of what an approval is about: the command it would run, or the \
     path it would touch."
);

bounded!(
    ActivityToolName,
    MAX_ADMISSION_ITEM_BYTES,
    "The name of a tool a child reported using.\n\nHeld to the admission-item \
     bound rather than the name bound: this is whatever the child called the \
     tool, not a name this domain issued."
);

bounded!(
    ConsumerId,
    MAX_OPERATION_ID_BYTES,
    "What a reader of one child's deliveries is called.\n\nA consumer id is never written into a path, so it only rejects NUL bytes within its size bound."
);
