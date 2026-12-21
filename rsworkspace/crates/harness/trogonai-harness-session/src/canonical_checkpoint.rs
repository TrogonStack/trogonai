//! Bounded checkpoint bytes published by the conversation archive rename.

pub(crate) use crate::constants::CHUNK_BYTES;
use crate::constants::JSON_CONTAINER_BUDGET;
pub(crate) use crate::constants::SCHEMA;
use crate::durable_state::RecoveryCheckpoint;
use crate::session_metadata::MAX_RECOVERY_CHECKPOINT_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::num::NonZeroU64;
use trogonai_harness_types::ContentHash;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Record {
    Chunk {
        instance: NonZeroU64,
        index: usize,
        total_bytes: usize,
        checksum: ContentHash,
        data: String,
    },
    Descriptor {
        instance: NonZeroU64,
        first_seq: u64,
        chunks: usize,
        total_bytes: usize,
        checksum: ContentHash,
        presence: Presence,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        predecessor: Option<Predecessor>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Predecessor {
    pub(crate) generation: ContentHash,
    pub(crate) manifest: Option<ContentHash>,
    pub(crate) permission: Option<ContentHash>,
    pub(crate) recovery: Option<ContentHash>,
}

impl Predecessor {
    pub(crate) fn matches(&self, name: &str, bytes: &[u8], value: &Value) -> bool {
        let digest = match name {
            crate::log_markers::MANIFEST_FILE => self.manifest.as_ref(),
            crate::session_metadata::PERMISSION_STATE_FILE => self.permission.as_ref(),
            crate::session_metadata::RECOVERY_CHECKPOINT_FILE => self.recovery.as_ref(),
            _ => None,
        };
        value.get("component_generation").and_then(Value::as_str) == Some(self.generation.to_string().as_str())
            && digest == Some(&ContentHash::of(bytes))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Presence {
    Present,
    Absent,
}

fn invalid() -> crate::conversation_event::ConversationEventError {
    crate::conversation_event::ConversationEventError::InvalidFrame
}

impl Record {
    fn validate(&self) -> Result<(), crate::conversation_event::ConversationEventError> {
        match self {
            Self::Chunk {
                index,
                total_bytes,
                data,
                ..
            } => {
                if *total_bytes == 0 || *total_bytes > MAX_RECOVERY_CHECKPOINT_BYTES {
                    return Err(invalid());
                }
                let start = index.checked_mul(CHUNK_BYTES).ok_or_else(invalid)?;
                if start >= *total_bytes {
                    return Err(invalid());
                }
                let bytes = (*total_bytes - start).min(CHUNK_BYTES);
                if data.len() != bytes.div_ceil(3).checked_mul(4).ok_or_else(invalid)? {
                    return Err(invalid());
                }
            }
            Self::Descriptor {
                first_seq,
                chunks,
                total_bytes,
                checksum,
                presence,
                predecessor,
                ..
            } => {
                if predecessor
                    .as_ref()
                    .is_some_and(|old| old.manifest.is_none() && old.permission.is_none() && old.recovery.is_none())
                {
                    return Err(invalid());
                }
                if *first_seq == 0
                    || *total_bytes > MAX_RECOVERY_CHECKPOINT_BYTES
                    || *chunks != total_bytes.div_ceil(CHUNK_BYTES)
                    || (*presence == Presence::Absent) != (*total_bytes == 0)
                    || (*total_bytes == 0 && *checksum != ContentHash::of(&[]))
                {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

/// Whether the frame's event is exactly `{"component_publication": {}}`.
///
/// This is the comparison with that literal, without building it: `record`
/// runs on every decoded frame, and the literal cost two allocations each time.
fn is_component_publication_event(value: &Value) -> bool {
    value.get("event").and_then(Value::as_object).is_some_and(|event| {
        event.len() == 1
            && event
                .get("component_publication")
                .and_then(Value::as_object)
                .is_some_and(serde_json::Map::is_empty)
    })
}

pub(crate) fn record(value: &Value) -> Result<Option<Record>, crate::conversation_event::ConversationEventError> {
    let schema = value
        .get("schema_version")
        .and_then(Value::as_u64)
        .ok_or_else(invalid)?;
    let Some(raw) = value.get("canonical_checkpoint") else {
        // Schema 4 is also the singular external-observation frame. Only a
        // component publication at that schema is a checkpoint carrier.
        let publication = is_component_publication_event(value);
        return if schema == u64::from(SCHEMA) && publication {
            Err(invalid())
        } else {
            Ok(None)
        };
    };
    if schema != u64::from(SCHEMA)
        || !is_component_publication_event(value)
        || value.get("compatibility_usage_totals").is_some()
    {
        return Err(invalid());
    }
    let object = value.as_object().ok_or_else(invalid)?;
    if object.keys().any(|key| {
        ![
            "schema_version",
            "seq",
            "timestamp_ms",
            "event",
            "canonical_checkpoint",
            "component_publication",
        ]
        .contains(&key.as_str())
    }) {
        return Err(invalid());
    }
    let record: Record = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    record.validate()?;
    match &record {
        Record::Chunk { .. } if value.get("component_publication").is_some() => {
            return Err(invalid());
        }
        Record::Descriptor { instance, .. } => {
            let Some(publication) = value.get("component_publication") else {
                return Ok(Some(record));
            };
            let fields = publication.as_object().ok_or_else(invalid)?;
            if fields.len() != 3
                || !["instance", "state", "images"]
                    .iter()
                    .all(|key| fields.contains_key(*key))
            {
                return Err(invalid());
            }
            if publication.get("instance").and_then(Value::as_u64) != Some(instance.get()) {
                return Err(invalid());
            }
            let state = publication.get("state").and_then(Value::as_str).ok_or_else(invalid)?;
            let state = crate::durable_state_codec::decode_state(state, crate::durable_state::DecodeLimits::default())
                .map_err(|_| invalid())?;
            if !state.history.is_empty()
                || state.recovery_checkpoint.is_some()
                || !state.component_images.is_empty()
                || !state.reply_usage.is_empty()
                || !state.task_contract.is_empty()
                || !state.adopted_transcript.is_empty()
                || state.total_input_tokens != 0
                || state.total_output_tokens != 0
            {
                return Err(invalid());
            }
            let images: std::collections::BTreeMap<String, Option<Vec<u8>>> =
                serde_json::from_value(publication.get("images").cloned().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
            let _ = images;
        }
        _ => {}
    }
    Ok(Some(record))
}

#[derive(Serialize)]
struct EmptyObject {}

#[derive(Serialize)]
struct ComponentPublicationEvent {
    component_publication: EmptyObject,
}

#[derive(Serialize)]
struct CheckpointFrame<'a> {
    schema_version: u8,
    seq: u64,
    timestamp_ms: i64,
    event: ComponentPublicationEvent,
    canonical_checkpoint: &'a Record,
}

pub(crate) fn frame(
    seq: u64,
    timestamp_ms: i64,
    record: &Record,
    controls: Option<&Value>,
) -> Result<String, crate::conversation_writer::ConversationWriterError> {
    record.validate()?;
    let mut value = serde_json::to_value(CheckpointFrame {
        schema_version: SCHEMA,
        seq,
        timestamp_ms,
        event: ComponentPublicationEvent {
            component_publication: EmptyObject {},
        },
        canonical_checkpoint: record,
    })
    .map_err(|_| crate::conversation_writer::ConversationWriterError::InvalidConversationFrame)?;
    if let Some(controls) = controls {
        value["component_publication"] = controls.clone();
    }
    // A full chunk is 1,398,104 base64 bytes, below the physical frame ceiling.
    let mut bytes = crate::durable_state_codec::bounded_json(&value, crate::event_log::EVENT_FRAME_MAX_BYTES - 1)
        .map_err(|_| crate::conversation_writer::ConversationWriterError::InvalidConversationFrame)?;
    bytes.push('\n');
    crate::conversation_event::decode_conversation_envelope(&bytes)?;
    Ok(bytes)
}

pub(crate) fn chunk(instance: NonZeroU64, index: usize, bytes: &[u8], total_bytes: usize) -> Record {
    Record::Chunk {
        instance,
        index,
        total_bytes,
        checksum: ContentHash::of(bytes),
        data: trogonai_harness_text::base64::encode(bytes),
    }
}

pub(crate) struct Publication {
    pub(crate) instance: NonZeroU64,
    pub(crate) seq: u64,
    pub(crate) end_bytes: u64,
    pub(crate) checkpoint: Option<RecoveryCheckpoint>,
    pub(crate) predecessor: Option<Predecessor>,
}

struct Pending {
    instance: NonZeroU64,
    first_seq: u64,
    total_bytes: usize,
    next_index: usize,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Scan {
    pub(crate) last_seq: u64,
    pub(crate) bytes: u64,
    pub(crate) publication: Option<Value>,
    pub(crate) canonical: Option<Publication>,
    pending: Option<Pending>,
    legacy_instance: Option<NonZeroU64>,
    legacy_publication: Option<Value>,
    turn_open: bool,
}

impl Scan {
    pub(crate) fn numeric_instance(&self) -> Option<NonZeroU64> {
        self.canonical
            .as_ref()
            .map(|value| value.instance)
            .or(self.legacy_instance)
    }

    fn observe_publication(
        &mut self,
        publication: &Value,
    ) -> Result<(), crate::conversation_event::ConversationEventError> {
        let state = publication.get("state").and_then(Value::as_str).ok_or_else(invalid)?;
        crate::durable_state_codec::decode_state(state, crate::durable_state::DecodeLimits::default())
            .map_err(|_| invalid())?;
        let _: std::collections::BTreeMap<String, Option<Vec<u8>>> =
            serde_json::from_value(publication.get("images").cloned().ok_or_else(invalid)?).map_err(|_| invalid())?;
        if let Some(instance) = publication.get("instance") {
            let instance = instance.as_u64().and_then(NonZeroU64::new).ok_or_else(invalid)?;
            if self.legacy_instance.is_some_and(|previous| instance < previous)
                || (self.legacy_instance == Some(instance) && self.legacy_publication.as_ref() != Some(publication))
            {
                return Err(invalid());
            }
            self.legacy_instance = Some(instance);
            self.legacy_publication = Some(publication.clone());
        } else if self.legacy_instance.is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn at_boundary(&self) -> bool {
        self.pending.is_none()
    }

    pub(crate) fn observe(&mut self, line: &str) -> Result<(), crate::conversation_event::ConversationEventError> {
        let (envelope, value) = crate::conversation_event::decode_conversation_envelope_and_value(line)?;
        self.observe_decoded(line, &FrameFacts::of(envelope, &value))
    }

    /// [`Scan::observe`] for a line `frames` has already decoded.
    pub(crate) fn observe_in(
        &mut self,
        frames: &crate::log_frames::LogFrames<'_>,
        line: &str,
    ) -> Result<(), crate::conversation_event::ConversationEventError> {
        self.observe_decoded(line, frames.facts(line)?.as_ref())
    }

    fn observe_decoded(
        &mut self,
        line: &str,
        facts: &FrameFacts,
    ) -> Result<(), crate::conversation_event::ConversationEventError> {
        let envelope = &facts.envelope;
        if envelope.seq != self.last_seq.checked_add(1).ok_or_else(invalid)? {
            return Err(invalid());
        }
        let record = facts.record.as_ref().map_err(|error| *error)?;
        if record.is_some() && self.turn_open {
            return Err(invalid());
        }
        match *record {
            Some(Record::Chunk {
                instance,
                index,
                total_bytes,
                checksum,
                ref data,
            }) => {
                if self.canonical.is_some() {
                    return Err(invalid());
                }
                if self.pending.is_none() {
                    if index != 0 {
                        return Err(invalid());
                    }
                    // validate() has checked the cumulative cap before this reservation.
                    self.pending = Some(Pending {
                        instance,
                        first_seq: envelope.seq,
                        total_bytes,
                        next_index: 0,
                        bytes: Vec::with_capacity(total_bytes),
                    });
                }
                let pending = self.pending.as_mut().ok_or_else(invalid)?;
                if pending.instance != instance
                    || pending.total_bytes != total_bytes
                    || pending.next_index != index
                    || envelope.seq != pending.first_seq.checked_add(index as u64).ok_or_else(invalid)?
                {
                    return Err(invalid());
                }
                let length = (total_bytes - index.checked_mul(CHUNK_BYTES).ok_or_else(invalid)?).min(CHUNK_BYTES);
                let end = pending.bytes.len().checked_add(length).ok_or_else(invalid)?;
                if end > pending.total_bytes {
                    return Err(invalid());
                }
                // record.validate() checks exact encoded length before base64 allocates a bounded chunk.
                let decoded = trogonai_harness_text::base64::decode(data).map_err(|_| invalid())?;
                if decoded.len() != length || ContentHash::of(&decoded) != checksum {
                    return Err(invalid());
                }
                pending.bytes.extend_from_slice(&decoded);
                pending.next_index += 1;
            }
            Some(Record::Descriptor {
                instance,
                first_seq,
                chunks,
                total_bytes,
                checksum,
                ref predecessor,
                ..
            }) => {
                if self.canonical.is_some()
                    || envelope.seq != first_seq.checked_add(chunks as u64).ok_or_else(invalid)?
                {
                    return Err(invalid());
                }
                let checkpoint = if chunks == 0 {
                    if self.pending.is_some() {
                        return Err(invalid());
                    }
                    None
                } else {
                    let pending = self.pending.take().ok_or_else(invalid)?;
                    if pending.instance != instance
                        || pending.first_seq != first_seq
                        || pending.next_index != chunks
                        || pending.total_bytes != total_bytes
                        || pending.bytes.len() != total_bytes
                        || ContentHash::of(&pending.bytes) != checksum
                    {
                        return Err(invalid());
                    }
                    let text = std::str::from_utf8(&pending.bytes).map_err(|_| invalid())?;
                    Some(
                        crate::durable_state_codec::parse_recovery_checkpoint(&strict_json(text)?)
                            .map_err(|_| invalid())?,
                    )
                };
                if self.legacy_instance.is_some_and(|previous| previous > instance) {
                    return Err(invalid());
                }
                if let Some(publication) = &facts.publication {
                    self.observe_publication(publication)?;
                }
                self.canonical = Some(Publication {
                    instance,
                    seq: envelope.seq,
                    end_bytes: self.bytes.checked_add(line.len() as u64).ok_or_else(invalid)?,
                    checkpoint,
                    predecessor: predecessor.clone(),
                });
                self.publication = facts.publication.clone();
            }
            None => {
                if self.pending.is_some() {
                    return Err(invalid());
                }
                if let Some(publication) = &facts.publication {
                    if self.canonical.is_some() {
                        return Err(invalid());
                    }
                    self.observe_publication(publication)?;
                    self.publication = Some(publication.clone());
                }
            }
        }
        self.turn_open = crate::conversation_writer::next_conversation_turn_open(self.turn_open, &envelope.event)
            .map_err(|_| invalid())?;
        self.last_seq = envelope.seq;
        self.bytes = self.bytes.checked_add(line.len() as u64).ok_or_else(invalid)?;
        Ok(())
    }

    pub(crate) fn finish(&self) -> Result<(), crate::conversation_event::ConversationEventError> {
        if self.pending.is_some() { Err(invalid()) } else { Ok(()) }
    }

    pub(crate) fn text(text: &str) -> Result<Self, crate::conversation_event::ConversationEventError> {
        Self::text_in(&crate::log_frames::LogFrames::lazy(text), text)
    }

    /// [`Scan::text`] over `text`, a prefix of the log `frames` decoded.
    pub(crate) fn text_in(
        frames: &crate::log_frames::LogFrames<'_>,
        text: &str,
    ) -> Result<Self, crate::conversation_event::ConversationEventError> {
        let mut scan = Self::default();
        for line in text.split_inclusive('\n') {
            scan.observe_in(frames, line)?;
        }
        scan.finish()?;
        Ok(scan)
    }
}

/// What [`Scan::observe`] needs from one decoded frame.
#[derive(Clone)]
pub(crate) struct FrameFacts {
    pub(crate) envelope: crate::conversation_event::ConversationEnvelope,
    record: Result<Option<Record>, crate::conversation_event::ConversationEventError>,
    publication: Option<Value>,
}

impl FrameFacts {
    pub(crate) fn of(envelope: crate::conversation_event::ConversationEnvelope, value: &Value) -> Self {
        Self {
            envelope,
            record: record(value),
            publication: value.get("component_publication").cloned(),
        }
    }
}

struct UniqueValue(Value);
impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = UniqueValue;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("unambiguous JSON")
            }
            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(value)
                    .map(|number| UniqueValue(Value::Number(number)))
                    .ok_or_else(|| E::custom("invalid number"))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(UniqueValue(value.into()))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueValue(value)) = access.next_element()? {
                    values.push(value);
                }
                Ok(UniqueValue(Value::Array(values)))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some(key) = access.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate JSON field"));
                    }
                    let UniqueValue(value) = access.next_value()?;
                    values.insert(key, value);
                }
                Ok(UniqueValue(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

pub(crate) fn strict_json(text: &str) -> Result<Value, crate::conversation_event::ConversationEventError> {
    serde_json::from_str::<UniqueValue>(text)
        .map(|value| value.0)
        .map_err(|_| invalid())
}

fn validate_wire_depth(text: &str) -> Result<(), crate::conversation_event::ConversationEventError> {
    let mut containers = [0_u8; JSON_CONTAINER_BUDGET];
    let mut depth = 0;
    let mut quoted = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    if depth == JSON_CONTAINER_BUDGET {
                        return Err(invalid());
                    }
                    containers[depth] = byte;
                    depth += 1;
                }
                b'}' | b']' => {
                    let opening = if byte == b'}' { b'{' } else { b'[' };
                    if depth == 0 || containers[depth - 1] != opening {
                        return Ok(());
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

struct DiscardSeed;

impl<'de> serde::de::DeserializeSeed<'de> for DiscardSeed {
    type Value = Option<u64>;
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DiscardSeed {
    type Value = Option<u64>;
    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("bounded JSON value")
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Some(value))
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        while access.next_element_seed(DiscardSeed)?.is_some() {}
        Ok(None)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        while access.next_key::<serde::de::IgnoredAny>()?.is_some() {
            access.next_value_seed(DiscardSeed)?;
        }
        Ok(None)
    }
}

/// A top-level envelope key, as far as the evidence pass cares.
///
/// Decoded without allocating: a key without escapes is compared in place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvelopeKey {
    SchemaVersion,
    CanonicalCheckpoint,
    ReadProjection,
    Other,
}

impl<'de> Deserialize<'de> for EnvelopeKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = EnvelopeKey;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an object key")
            }
            fn visit_str<E: serde::de::Error>(self, key: &str) -> Result<EnvelopeKey, E> {
                Ok(match key {
                    "schema_version" => EnvelopeKey::SchemaVersion,
                    "canonical_checkpoint" => EnvelopeKey::CanonicalCheckpoint,
                    "read_projection" => EnvelopeKey::ReadProjection,
                    _ => EnvelopeKey::Other,
                })
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

#[derive(Default)]
struct EnvelopeEvidence {
    canonical: bool,
    duplicate_schema: bool,
    read_projection: bool,
}

#[cfg(test)]
thread_local! {
    static FRAME_PARSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many frames this thread has parsed, for a test that holds a reader to
/// reading each frame once. Every per-line parse of a log goes through
/// [`envelope_evidence`], so the count is the number of times a log's lines
/// were read as JSON.
#[cfg(test)]
pub(crate) fn frame_parses() -> u64 {
    FRAME_PARSES.with(std::cell::Cell::get)
}

fn envelope_evidence(text: &str) -> Result<EnvelopeEvidence, crate::conversation_event::ConversationEventError> {
    #[cfg(test)]
    FRAME_PARSES.with(|count| count.set(count.get() + 1));
    if text.len() > crate::event_log::EVENT_FRAME_MAX_BYTES {
        return Err(invalid());
    }
    validate_wire_depth(text)?;
    struct Seed<'a>(&'a mut EnvelopeEvidence);
    impl<'de> serde::de::DeserializeSeed<'de> for Seed<'_> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
            struct Visitor<'a>(&'a mut EnvelopeEvidence);
            impl<'de> serde::de::Visitor<'de> for Visitor<'_> {
                type Value = ();
                fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    formatter.write_str("conversation envelope")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(self, mut access: A) -> Result<(), A::Error> {
                    let mut schema_seen = false;
                    while let Some(key) = access.next_key::<EnvelopeKey>()? {
                        match key {
                            EnvelopeKey::SchemaVersion => {
                                self.0.duplicate_schema |= schema_seen;
                                schema_seen = true;
                                let value = access.next_value_seed(DiscardSeed)?;
                                let projected = value.is_some_and(|version| {
                                    u8::try_from(version).is_ok_and(crate::logical_read::is_projection_schema)
                                });
                                self.0.read_projection |= projected;
                                self.0.canonical |= value == Some(u64::from(SCHEMA)) || projected;
                            }
                            EnvelopeKey::CanonicalCheckpoint | EnvelopeKey::ReadProjection => {
                                self.0.read_projection |= key == EnvelopeKey::ReadProjection;
                                self.0.canonical = true;
                                access.next_value_seed(DiscardSeed)?;
                            }
                            EnvelopeKey::Other => {
                                access.next_value_seed(DiscardSeed)?;
                            }
                        }
                    }
                    Ok(())
                }
            }
            deserializer.deserialize_map(Visitor(self.0))
        }
    }
    let mut evidence = EnvelopeEvidence::default();
    let mut deserializer = serde_json::Deserializer::from_str(text);
    // The wire-depth scan above already rejects more than JSON_CONTAINER_BUDGET nested containers, below the
    // parser's own recursion limit, so the parse result needs no recursion-limit check: any other parse error
    // keeps the evidence gathered so far.
    let _ = serde::de::DeserializeSeed::deserialize(Seed(&mut evidence), &mut deserializer);
    Ok(evidence)
}

pub(crate) fn recognizable_canonical_tail(
    text: &str,
) -> Result<bool, crate::conversation_event::ConversationEventError> {
    let evidence = envelope_evidence(text)?;
    Ok(evidence.canonical || evidence.duplicate_schema)
}

pub(crate) fn decode_json(text: &str) -> Result<Value, crate::conversation_event::ConversationEventError> {
    decode_json_with(envelope_evidence(text)?, text)
}

/// [`is_read_projection_frame`] and [`decode_json`] of `text` from one parse.
pub(crate) fn read_projection_and_json(
    text: &str,
) -> (bool, Result<Value, crate::conversation_event::ConversationEventError>) {
    let evidence = envelope_evidence(text);
    let read_projection = evidence.as_ref().is_ok_and(|evidence| evidence.read_projection);
    (
        read_projection,
        evidence.and_then(|evidence| decode_json_with(evidence, text)),
    )
}

fn decode_json_with(
    evidence: EnvelopeEvidence,
    text: &str,
) -> Result<Value, crate::conversation_event::ConversationEventError> {
    if evidence.duplicate_schema {
        return Err(invalid());
    }
    if evidence.canonical {
        strict_json(text)
    } else {
        serde_json::from_str(text).map_err(|_| invalid())
    }
}

/// Whether `text` is a read-projection frame: a projection `schema_version`
/// or a `read_projection` field at the top level.
///
/// The evidence pass sees every top-level key and every `schema_version`
/// value, so it answers this alone. Decoding the frame as well, as this once
/// did, cannot find a projection the evidence missed; it only made every
/// replay decode every frame one more time.
pub(crate) fn is_read_projection_frame(text: &str) -> bool {
    envelope_evidence(text).is_ok_and(|evidence| evidence.read_projection)
}

#[cfg(test)]
#[path = "canonical_checkpoint_tests.rs"]
mod tests;
