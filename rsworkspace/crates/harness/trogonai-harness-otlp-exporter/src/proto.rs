//! The few protobuf wire operations OTLP needs, written by hand.
//!
//! OTLP is a handful of messages, and every field this crate sends is a
//! varint, a fixed-width number or a length-delimited run of bytes. Writing
//! those directly keeps a code generator and its runtime out of the
//! component; the tests decode the output with the upstream generated
//! messages, so a wrong field number cannot pass unnoticed.

use crate::constants::{FIXED32, FIXED64, LEN, VARINT};

/// A message being written. Nested messages are written into their own
/// buffer and then embedded, which costs a copy and saves computing lengths
/// ahead of time.
#[derive(Debug, Default, Clone)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    /// An empty message.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The encoded message.
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }

    /// Whether nothing has been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn tag(&mut self, field: u32, wire: u32) {
        self.raw_varint(u64::from(field << 3 | wire));
    }

    fn raw_varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            // Truncation is the encoding: each byte carries seven bits.
            #[allow(clippy::cast_possible_truncation)]
            self.bytes.push((value as u8) | 0x80);
            value >>= 7;
        }
        #[allow(clippy::cast_possible_truncation)]
        self.bytes.push(value as u8);
    }

    /// An unsigned varint field (`uint32`, `uint64`, an enum, a `bool`).
    /// Zero is the default and is not written.
    pub fn varint(&mut self, field: u32, value: u64) {
        if value != 0 {
            self.tag(field, VARINT);
            self.raw_varint(value);
        }
    }

    /// A varint field written even when zero, for a member of a `oneof`:
    /// there, an absent field and a zero one mean different things.
    pub fn varint_always(&mut self, field: u32, value: u64) {
        self.tag(field, VARINT);
        self.raw_varint(value);
    }

    /// A `fixed64` (or `sfixed64`) field written even when zero, for a
    /// member of a `oneof` or a count that must be stated.
    pub fn fixed64_always(&mut self, field: u32, value: u64) {
        self.tag(field, FIXED64);
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// A `string` field written even when empty, for a member of a `oneof`.
    pub fn string_always(&mut self, field: u32, value: &str) {
        self.tag(field, LEN);
        self.raw_varint(value.len() as u64);
        self.bytes.extend_from_slice(value.as_bytes());
    }

    /// A `bool` field, written only when true.
    pub fn boolean(&mut self, field: u32, value: bool) {
        self.varint(field, u64::from(value));
    }

    /// A `fixed64` field, written only when nonzero.
    pub fn fixed64(&mut self, field: u32, value: u64) {
        if value != 0 {
            self.tag(field, FIXED64);
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
    }

    /// A `fixed32` field, written only when nonzero.
    pub fn fixed32(&mut self, field: u32, value: u32) {
        if value != 0 {
            self.tag(field, FIXED32);
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
    }

    /// A `double` field, written even when zero: OTLP's `optional double`
    /// fields (a histogram's sum, min and max) distinguish zero from absent.
    pub fn double(&mut self, field: u32, value: f64) {
        self.tag(field, FIXED64);
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// A `bytes` field, written only when nonempty.
    pub fn bytes(&mut self, field: u32, value: &[u8]) {
        if !value.is_empty() {
            self.tag(field, LEN);
            self.raw_varint(value.len() as u64);
            self.bytes.extend_from_slice(value);
        }
    }

    /// A `string` field, written only when nonempty.
    pub fn string(&mut self, field: u32, value: &str) {
        self.bytes(field, value.as_bytes());
    }

    /// An embedded message, written even when empty: a present-but-empty
    /// message is not the same as an absent one.
    pub fn message(&mut self, field: u32, message: Writer) {
        self.tag(field, LEN);
        self.raw_varint(message.bytes.len() as u64);
        self.bytes.extend_from_slice(&message.bytes);
    }

    /// A packed `repeated fixed64` field.
    pub fn packed_fixed64(&mut self, field: u32, values: &[u64]) {
        if values.is_empty() {
            return;
        }
        self.tag(field, LEN);
        self.raw_varint((values.len() * 8) as u64);
        for value in values {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
    }

    /// A packed `repeated double` field.
    pub fn packed_double(&mut self, field: u32, values: &[f64]) {
        if values.is_empty() {
            return;
        }
        self.tag(field, LEN);
        self.raw_varint((values.len() * 8) as u64);
        for value in values {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
}

/// One field read back from a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field<'a> {
    /// A varint.
    Varint(u64),
    /// A length-delimited run of bytes: a string, bytes or a message.
    Bytes(&'a [u8]),
    /// A 64- or 32-bit value this crate never needs to read.
    Fixed,
}

/// Reads the top-level fields of a message, in order.
///
/// Only as much as an export response needs: the partial-success counts.
/// Anything malformed ends the iteration, because a response that cannot be
/// read is treated as a full success rather than retried.
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Reads `bytes`.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.rest.split_first()?;
            self.rest = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = (u32, Field<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let key = self.varint()?;
        let field = u32::try_from(key >> 3).ok()?;
        let value = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 => {
                self.rest = self.rest.get(8..)?;
                Field::Fixed
            }
            2 => {
                let len = usize::try_from(self.varint()?).ok()?;
                let (value, rest) = self.rest.split_at_checked(len)?;
                self.rest = rest;
                Field::Bytes(value)
            }
            5 => {
                self.rest = self.rest.get(4..)?;
                Field::Fixed
            }
            _ => return None,
        };
        Some((field, value))
    }
}

/// What the collector said it rejected from an accepted export.
///
/// Both `ExportTraceServiceResponse` and `ExportMetricsServiceResponse` put
/// their partial success at field 1, with the rejected count at field 1 of
/// that and the message at field 2.
#[must_use]
pub fn rejected_count(response: &[u8]) -> u64 {
    Reader::new(response)
        .filter_map(|(field, value)| match (field, value) {
            (1, Field::Bytes(partial)) => Some(partial),
            _ => None,
        })
        .flat_map(Reader::new)
        .filter_map(|(field, value)| match (field, value) {
            (1, Field::Varint(count)) => Some(count),
            _ => None,
        })
        .sum()
}

#[cfg(test)]
mod tests;
