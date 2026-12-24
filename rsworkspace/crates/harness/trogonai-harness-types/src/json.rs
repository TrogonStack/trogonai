//! Whether provider-supplied text is a single complete JSON document.

use std::collections::BTreeSet;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

/// Whether `text` is one complete JSON document with no repeated object key.
#[must_use]
pub fn is_strict_document(text: &str) -> bool {
    strict_document_fault(text).is_none()
}

/// Why text failed to be one strict document, located by position only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentFault {
    /// The text ended before the value was complete.
    Truncated,
    /// Parsing stopped at the byte at `offset`.
    Syntax {
        /// Byte offset of the byte parsing stopped at.
        offset: usize,
    },
    /// The syntax was complete, but the value was refused, such as an object
    /// that repeats a key.
    RejectedValue,
}

/// The reason `text` is not one strict document, or `None` when it is one.
#[must_use]
pub fn strict_document_fault(text: &str) -> Option<DocumentFault> {
    let error = serde_json::from_str::<Walked>(text).err()?;
    Some(match error.classify() {
        serde_json::error::Category::Eof => DocumentFault::Truncated,
        serde_json::error::Category::Data => DocumentFault::RejectedValue,
        serde_json::error::Category::Syntax | serde_json::error::Category::Io => DocumentFault::Syntax {
            offset: byte_offset(text, error.line(), error.column()),
        },
    })
}

/// The offset of the byte a parser error points just past.
fn byte_offset(text: &str, line: usize, column: usize) -> usize {
    let start_of_line = match line.checked_sub(2) {
        None => 0,
        Some(preceding) => text
            .match_indices('\n')
            .nth(preceding)
            .map_or(text.len(), |(index, _)| index + 1),
    };
    (start_of_line + column).saturating_sub(1).min(text.len())
}

/// A document that was walked and not kept.
struct Walked;

impl<'de> Deserialize<'de> for Walked {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(Walk)
    }
}

struct Walk;

impl<'de> Visitor<'de> for Walk {
    type Value = Walked;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_str<E>(self, _: &str) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_unit<E>(self) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_none<E>(self) -> Result<Walked, E> {
        Ok(Walked)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Walked, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(Walk)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Walked, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq.next_element::<Walked>()?.is_some() {}
        Ok(Walked)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Walked, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            map.next_value::<Walked>()?;
            if !seen.insert(key) {
                return Err(de::Error::custom("duplicate object key"));
            }
        }
        Ok(Walked)
    }
}

#[cfg(test)]
mod tests;
