//! Encoding a value for a model and cutting it to a length, in that order.
//!
//! Encoding first and cutting second is what makes the length mean anything:
//! the bound is on what the model actually receives, and encoding can make text
//! several times longer than it started. Cutting first would let an escaped
//! value sail past a limit that was supposed to hold it.
//!
//! Cutting an encoded value has its own hazard. An entity is written as a run
//! of bytes that only means something whole, so a cut landing inside one leaves
//! a fragment that reads as literal text rather than the character it stood
//! for. The cut therefore backs off to before an entity it would have split.
//!
//! What was there before the cut is reported alongside, because a caller that
//! has to tell a person their text was shortened needs the length it would
//! have been, not the length it now is.

use trogonai_harness_text::ModelScalar;
use trogonai_harness_text::boundary::prefix_by_bytes;

/// An encoded value, cut to a length, and the length it had before the cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedEncodedScalar {
    /// The encoded value, no longer than the bound it was given.
    pub text: String,
    /// How long the encoded value was before anything was cut.
    pub observed_bytes: usize,
}

impl BoundedEncodedScalar {
    /// Whether the value had to be cut to fit.
    #[must_use]
    pub const fn was_cut(&self) -> bool {
        self.observed_bytes > self.text.len()
    }
}

/// Encodes `value` for a model and cuts it to `max_bytes`.
#[must_use]
pub fn bounded_encoded_scalar(value: &str, max_bytes: usize) -> BoundedEncodedScalar {
    let encoded = ModelScalar::encode(value).into_string();
    let observed_bytes = encoded.len();
    if observed_bytes <= max_bytes {
        return BoundedEncodedScalar {
            text: encoded,
            observed_bytes,
        };
    }

    let mut prefix_len = prefix_by_bytes(&encoded, max_bytes).len();
    if let Some(ampersand) = encoded[..prefix_len].rfind('&')
        && !encoded[ampersand..prefix_len].contains(';')
    {
        prefix_len = ampersand;
    }
    let mut text = encoded;
    text.truncate(prefix_len);
    BoundedEncodedScalar { text, observed_bytes }
}

#[cfg(test)]
mod tests;
