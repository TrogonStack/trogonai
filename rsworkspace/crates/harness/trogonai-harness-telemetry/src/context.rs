//! W3C Trace Context: where an operation sits in a distributed trace.
//!
//! The wire forms follow the W3C Trace Context recommendation so any client,
//! gateway or collector can read them: `traceparent` is
//! `{version}-{trace-id}-{parent-id}-{flags}` in lowercase hexadecimal, and
//! `tracestate` is an opaque list the harness carries but never interprets.
//! ACP and MCP carry both under the same names at the root of `_meta`.

use trogonai_harness_host::Entropy;
use trogonai_harness_types::hex;

/// Identifies one trace: every span of one request, across every process it touched.
///
/// Never all zeros, which the recommendation reserves for "invalid".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceId([u8; 16]);

impl TraceId {
    /// The identity in these bytes, or `None` when they are all zero.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 16]) -> Option<Self> {
        (bytes != [0; 16]).then_some(Self(bytes))
    }

    /// The sixteen bytes, as OTLP carries them.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 16] {
        self.0
    }
}

impl std::fmt::Display for TraceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(&self.0))
    }
}

/// Identifies one span within its trace.
///
/// Never all zeros, for the same reason as [`TraceId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId([u8; 8]);

impl SpanId {
    /// The identity in these bytes, or `None` when they are all zero.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 8]) -> Option<Self> {
        (bytes != [0; 8]).then_some(Self(bytes))
    }

    /// The eight bytes, as OTLP carries them.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 8] {
        self.0
    }
}

impl std::fmt::Display for SpanId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(&self.0))
    }
}

/// The trace flags the recommendation defines.
///
/// Only the defined bits survive: the recommendation requires a participant to
/// pass on zero for any flag it does not understand, so an unknown bit is
/// dropped on the way in rather than echoed on the way out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceFlags(u8);

impl TraceFlags {
    const SAMPLED: u8 = 0x01;
    const RANDOM: u8 = 0x02;
    const KNOWN: u8 = Self::SAMPLED | Self::RANDOM;

    /// Flags for a trace this harness starts: recorded, with a trace id drawn
    /// entirely from the host's entropy.
    pub const LOCAL_ROOT: Self = Self(Self::SAMPLED | Self::RANDOM);

    /// The defined flags among these bits.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & Self::KNOWN)
    }

    /// The bits, as `traceparent` and OTLP carry them.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether the caller that started the trace is recording it.
    #[must_use]
    pub const fn sampled(self) -> bool {
        self.0 & Self::SAMPLED != 0
    }
}

/// Where one span sits: its trace, its own identity, and the trace's flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanContext {
    /// The trace the span belongs to.
    pub trace_id: TraceId,
    /// The span itself.
    pub span_id: SpanId,
    /// The flags the trace carries.
    pub flags: TraceFlags,
}

impl SpanContext {
    /// Reads a `traceparent` value.
    ///
    /// A later version than `00` is read for the fields `00` defines and the
    /// rest is ignored, as the recommendation asks, so a newer client still
    /// joins its trace.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidTraceParentError`] when the value is not one the
    /// recommendation lets a participant continue. The caller then starts a
    /// trace of its own rather than failing the request.
    pub fn from_traceparent(value: &str) -> Result<Self, InvalidTraceParentError> {
        const VERSION_00_LEN: usize = 55;
        let bytes = value.as_bytes();
        // Checked first so every slice below falls on a character boundary.
        if !value.is_ascii() || bytes.len() < VERSION_00_LEN {
            return Err(InvalidTraceParentError::Malformed);
        }
        let version = lowercase_hex::<1>(&value[0..2]).ok_or(InvalidTraceParentError::Malformed)?;
        match version {
            [0xff] => return Err(InvalidTraceParentError::ForbiddenVersion),
            [0x00] if bytes.len() != VERSION_00_LEN => return Err(InvalidTraceParentError::Malformed),
            _ if bytes.len() > VERSION_00_LEN && bytes[VERSION_00_LEN] != b'-' => {
                return Err(InvalidTraceParentError::Malformed);
            }
            _ => {}
        }
        if bytes[2] != b'-' || bytes[35] != b'-' || bytes[52] != b'-' {
            return Err(InvalidTraceParentError::Malformed);
        }
        let trace_id = lowercase_hex::<16>(&value[3..35]).ok_or(InvalidTraceParentError::Malformed)?;
        let span_id = lowercase_hex::<8>(&value[36..52]).ok_or(InvalidTraceParentError::Malformed)?;
        let [flags] = lowercase_hex::<1>(&value[53..55]).ok_or(InvalidTraceParentError::Malformed)?;
        Ok(Self {
            trace_id: TraceId::from_bytes(trace_id).ok_or(InvalidTraceParentError::ZeroTraceId)?,
            span_id: SpanId::from_bytes(span_id).ok_or(InvalidTraceParentError::ZeroParentId)?,
            flags: TraceFlags::from_bits(flags),
        })
    }

    /// The `traceparent` value that makes this span the parent of the receiver's work.
    ///
    /// Always version `00`: it is the version this harness reads in full.
    #[must_use]
    pub fn traceparent(&self) -> String {
        format!("00-{}-{}-{:02x}", self.trace_id, self.span_id, self.flags.bits())
    }
}

/// Why a `traceparent` value cannot be continued.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidTraceParentError {
    /// The value is not `{version}-{trace-id}-{parent-id}-{flags}` in
    /// lowercase hexadecimal of the right lengths.
    #[error("traceparent is not four lowercase hexadecimal fields of the required lengths")]
    Malformed,
    /// Version `ff`, which the recommendation forbids.
    #[error("traceparent version ff is forbidden")]
    ForbiddenVersion,
    /// The trace id is all zeros.
    #[error("traceparent names the all-zero trace id")]
    ZeroTraceId,
    /// The parent id is all zeros.
    #[error("traceparent names the all-zero parent id")]
    ZeroParentId,
}

/// A `tracestate` value, carried on without being read.
///
/// The harness adds no entry of its own, so the value only needs to be safe to
/// pass on: printable ASCII, and no longer than the 512 characters the
/// recommendation asks every participant to propagate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TraceState(String);

impl TraceState {
    /// The longest value carried on.
    pub const MAX_LEN: usize = 512;

    /// The value to carry on, or `None` when there is nothing safe to carry.
    ///
    /// A value over the limit loses whole list members from its end until it
    /// fits, which is how the recommendation says to shorten one. A value with
    /// a byte outside printable ASCII is dropped entirely: it was never valid,
    /// and passing it on would hand the next participant the same problem.
    #[must_use]
    pub fn new(value: &str) -> Option<Self> {
        if value.bytes().any(|byte| !(b' '..=b'~').contains(&byte)) {
            return None;
        }
        let mut kept = String::with_capacity(value.len().min(Self::MAX_LEN));
        for member in value.split(',').map(str::trim).filter(|m| !m.is_empty()) {
            let separator = usize::from(!kept.is_empty());
            if kept.len() + separator + member.len() > Self::MAX_LEN {
                break;
            }
            if separator == 1 {
                kept.push(',');
            }
            kept.push_str(member);
        }
        (!kept.is_empty()).then_some(Self(kept))
    }

    /// The value as it goes on the wire.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Draws span identities from the host's entropy.
///
/// Ids are drawn rather than derived from session or turn numbers so that two
/// processes, or two runs of one session, never collide in a shared backend.
pub struct SpanMint<'a> {
    entropy: &'a dyn Entropy,
}

impl<'a> SpanMint<'a> {
    /// A mint drawing from `entropy`.
    #[must_use]
    pub fn new(entropy: &'a dyn Entropy) -> Self {
        Self { entropy }
    }

    /// The first span of a trace this harness starts.
    #[must_use]
    pub fn root(&self) -> SpanContext {
        SpanContext {
            trace_id: TraceId(self.nonzero::<16>()),
            span_id: SpanId(self.nonzero::<8>()),
            flags: TraceFlags::LOCAL_ROOT,
        }
    }

    /// A new span inside `parent`'s trace, carrying its flags.
    #[must_use]
    pub fn child_of(&self, parent: &SpanContext) -> SpanContext {
        SpanContext {
            trace_id: parent.trace_id,
            span_id: SpanId(self.nonzero::<8>()),
            flags: parent.flags,
        }
    }

    /// Bytes that are not all zero.
    ///
    /// Entropy that keeps answering zeros is broken or a test double; rather
    /// than spin, the last byte is forced to one after a few draws so the id
    /// stays valid.
    fn nonzero<const N: usize>(&self) -> [u8; N] {
        let mut bytes = [0; N];
        for _ in 0..4 {
            self.entropy.fill(&mut bytes);
            if bytes != [0; N] {
                return bytes;
            }
        }
        bytes[N - 1] = 1;
        bytes
    }
}

/// Exactly `N` bytes from `2 * N` lowercase hexadecimal digits.
///
/// The recommendation spells every field in lowercase, and a participant that
/// sends uppercase is not one whose ids can be trusted to round-trip.
fn lowercase_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.bytes().any(|byte| !matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    hex::decode_array::<N>(text)
}

#[cfg(test)]
mod tests;
