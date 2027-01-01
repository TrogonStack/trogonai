/// Borrowed event data passed to a domain event decoder.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct EventData<'a> {
    /// Persistent event type name stored with the payload.
    pub event_type: &'a str,
    /// Serialized domain event payload.
    pub payload: &'a [u8],
}

impl<'a> EventData<'a> {
    /// Creates borrowed decoder input without copying the payload.
    pub const fn new(event_type: &'a str, payload: &'a [u8]) -> Self {
        Self { event_type, payload }
    }
}

/// Decodes stored events owned by this event set, including historical aliases.
///
/// Return `Ok(Some(event))` for a decoded event. Return `Ok(None)` only for
/// event types outside this event set that replay may safely skip. The
/// envelope still counts toward the stream position.
///
/// Return `Err` for malformed payloads and unsupported revisions of owned
/// events. A decoder for an exclusive stream can also reject foreign types.
pub trait EventDecode: Sized {
    /// Deserialization or migration error returned by the application codec.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Decodes an owned event or indicates that the envelope can be skipped.
    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error>;
}

#[cfg(test)]
mod tests;
