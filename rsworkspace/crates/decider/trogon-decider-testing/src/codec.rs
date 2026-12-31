use std::fmt::Debug;

use trogon_decider::{EventData, EventDecode, EventEncode, EventType};

/// Asserts that an event survives a codec round trip: [`EventEncode::encode`] followed
/// by [`EventDecode::decode`] against the event's own [`EventType::event_type`].
///
/// This catches payloads that change during serialization and decoders
/// that return `Ok(None)` for an event type their own encoder emits.
///
/// To check an alias or migration, call [`EventDecode::decode`] directly with
/// [`EventData`] containing the historical type and payload.
///
/// # Example
///
/// ```
/// use trogon_decider_testing::assert_round_trips;
/// use trogon_decider::{EventData, EventDecode, EventEncode, EventType};
///
/// #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
/// #[error("widget event codec failure")]
/// struct WidgetEventCodecError;
///
/// #[derive(Debug, Clone, PartialEq, Eq)]
/// enum WidgetEvent {
///     Created { name: String },
/// }
///
/// impl EventType for WidgetEvent {
///     type Error = WidgetEventCodecError;
///
///     fn event_type(&self) -> Result<&'static str, Self::Error> {
///         match self {
///             Self::Created { .. } => Ok("widget.created.v2"),
///         }
///     }
/// }
///
/// impl EventEncode for WidgetEvent {
///     type Error = WidgetEventCodecError;
///
///     fn encode(&self) -> Result<Vec<u8>, Self::Error> {
///         match self {
///             Self::Created { name } => Ok(name.clone().into_bytes()),
///         }
///     }
/// }
///
/// impl EventDecode for WidgetEvent {
///     type Error = WidgetEventCodecError;
///
///     fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
///         if !matches!(event.event_type, "widget.created.v2" | "widget.created") {
///             return Ok(None);
///         }
///         let name = String::from_utf8(event.payload.to_vec()).map_err(|_| WidgetEventCodecError)?;
///         Ok(Some(Self::Created { name }))
///     }
/// }
///
/// assert_round_trips(WidgetEvent::Created { name: "widget-1".to_string() });
///
/// // Aliases are asserted separately, against the historical event type string.
/// let aliased = WidgetEvent::decode(EventData::new("widget.created", b"widget-1")).unwrap();
/// assert_eq!(aliased, Some(WidgetEvent::Created { name: "widget-1".to_string() }));
/// ```
pub fn assert_round_trips<E>(event: E)
where
    E: EventType + EventEncode + EventDecode + PartialEq + Debug,
{
    let event_type = event
        .event_type()
        .unwrap_or_else(|error| panic!("assert_round_trips(...) failed to resolve event type: {error}"));
    let payload = event
        .encode()
        .unwrap_or_else(|error| panic!("assert_round_trips(...) failed to encode event: {error}"));
    let decoded = E::decode(EventData::new(event_type, &payload))
        .unwrap_or_else(|error| panic!("assert_round_trips(...) failed to decode event: {error}"));

    assert_eq!(
        decoded,
        Some(event),
        "assert_round_trips(...) decoded event did not match the original after a codec round trip"
    );
}

#[cfg(test)]
mod tests;
