use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use trogonai_harness_types::ContentHash;

use crate::json_object::object;
use crate::terminal::trogonstack::trogonai::artifacts::{
    ArtifactError, ArtifactId, ArtifactRef, BinaryContent, Content, ContentValue, Format, Lifetime, Payload, ReadChunk,
    SearchHit, SearchPage,
};

mod constants;
pub(crate) use constants::MAX_ARTIFACT_BYTES;
use constants::{
    MAX_ARTIFACT_MEDIA_TYPE_BYTES, MAX_ARTIFACT_SCOPES, MAX_OPEN_ARTIFACTS, MAX_RETAINED_ARTIFACT_BYTES,
    MAX_RETAINED_ARTIFACT_MEDIA_TYPE_BYTES, MAX_RETAINED_ARTIFACTS, MAX_SEARCH_HITS,
};

static NEXT_SCOPE: AtomicU64 = AtomicU64::new(1);

struct StoredArtifact {
    reference: ArtifactRef,
    bytes: Vec<u8>,
    owners: HashSet<String>,
    lifetime: Lifetime,
}

#[derive(Default)]
struct State {
    next_resource: u32,
    next_artifact: u64,
    scopes: HashSet<u32>,
    open_artifacts: HashMap<u32, String>,
    artifacts: HashMap<String, StoredArtifact>,
}

pub(crate) struct ArtifactService {
    scope_id: String,
    state: Mutex<State>,
    #[cfg(test)]
    line_number_scan_bytes: std::sync::atomic::AtomicUsize,
}

impl Default for ArtifactService {
    fn default() -> Self {
        Self {
            scope_id: format!("scope-{}", NEXT_SCOPE.fetch_add(1, Ordering::Relaxed)),
            state: Mutex::new(State::default()),
            #[cfg(test)]
            line_number_scan_bytes: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ArtifactService {
    pub(crate) fn live_resources(&self) -> anyhow::Result<(usize, usize, usize, usize)> {
        let state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("artifact resource state poisoned"))?;
        Ok((
            state.scopes.len(),
            state.open_artifacts.len(),
            state.artifacts.len(),
            state.artifacts.values().map(|value| value.bytes.len()).sum(),
        ))
    }

    pub(crate) fn current_scope(&self) -> Result<u32, ArtifactError> {
        let mut state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        if state.scopes.len() >= MAX_ARTIFACT_SCOPES {
            return Err(ArtifactError::TooLarge);
        }
        let resource = next_resource(&mut state)?;
        state.scopes.insert(resource);
        Ok(resource)
    }

    pub(crate) fn drop_scope(&self, resource: u32) {
        if let Ok(mut state) = self.state.lock() {
            state.scopes.remove(&resource);
            if state.scopes.is_empty() {
                // Invocation artifacts belong to this host session's open scope
                // handles. Dropping the last handle releases that ownership and
                // deletes the bytes only when no owner remains. Session
                // artifacts stay: a persisted turn can still name one after
                // every handle is gone, and this service has no index of those
                // names. `release` is what collects a session artifact, and
                // only once its owner set is empty.
                let scope_id = self.scope_id.clone();
                let mut discarded = HashSet::new();
                for (id, artifact) in &mut state.artifacts {
                    if artifact.lifetime != Lifetime::Invocation {
                        continue;
                    }
                    artifact.owners.remove(&scope_id);
                    if artifact.owners.is_empty() {
                        discarded.insert(id.clone());
                    }
                }
                state.artifacts.retain(|id, _| !discarded.contains(id));
                state.open_artifacts.retain(|_, id| !discarded.contains(id));
            }
        }
    }

    pub(crate) fn reset(&mut self) {
        self.scope_id = format!("scope-{}", NEXT_SCOPE.fetch_add(1, Ordering::Relaxed));
        self.state = Mutex::new(State::default());
    }

    pub(crate) fn put(&self, scope: u32, payload: Payload, lifetime: Lifetime) -> Result<ArtifactRef, ArtifactError> {
        self.put_validated(scope, payload, lifetime, |_, _| Ok(()))
            .map(|(reference, ())| reference)
    }

    fn put_validated<T>(
        &self,
        scope: u32,
        payload: Payload,
        lifetime: Lifetime,
        validate: impl FnOnce(&str, &[u8]) -> Result<T, ArtifactError>,
    ) -> Result<(ArtifactRef, T), ArtifactError> {
        let (format, media_type, bytes) = encode_payload(payload)?;
        if bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(ArtifactError::TooLarge);
        }
        let mut state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        self.require_scope(&state, scope)?;
        if state.artifacts.len() >= MAX_RETAINED_ARTIFACTS {
            return Err(ArtifactError::TooLarge);
        }
        let retained_bytes = state
            .artifacts
            .values()
            .try_fold(bytes.len(), |total, artifact| total.checked_add(artifact.bytes.len()))
            .ok_or(ArtifactError::TooLarge)?;
        if retained_bytes > MAX_RETAINED_ARTIFACT_BYTES {
            return Err(ArtifactError::TooLarge);
        }
        if media_type.len() > MAX_ARTIFACT_MEDIA_TYPE_BYTES {
            return Err(ArtifactError::TooLarge);
        }
        let retained_media_type_bytes = state
            .artifacts
            .values()
            .try_fold(media_type.len(), |total, artifact| {
                total.checked_add(artifact.reference.media_type.len())
            })
            .ok_or(ArtifactError::TooLarge)?;
        if retained_media_type_bytes > MAX_RETAINED_ARTIFACT_MEDIA_TYPE_BYTES {
            return Err(ArtifactError::TooLarge);
        }
        let validated = validate(&media_type, &bytes)?;
        let media_type = media_type.into_boxed_str().into_string();
        state.next_artifact = state.next_artifact.checked_add(1).ok_or(ArtifactError::Failed)?;
        let digest = ContentHash::of(&bytes);
        let id = format!("artifact-{}-{digest}", state.next_artifact);
        let reference = ArtifactRef {
            id: ArtifactId { value: id.clone() },
            scope_id: crate::terminal::trogonstack::trogonai::artifacts::ArtifactScopeId {
                value: self.scope_id.clone(),
            },
            format,
            media_type,
            byte_length: bytes.len() as u64,
            sha256: digest.as_bytes().to_vec(),
            expires_at_millis: None,
        };
        state.artifacts.insert(
            id,
            StoredArtifact {
                reference: reference.clone(),
                bytes,
                owners: HashSet::from([self.scope_id.clone()]),
                lifetime,
            },
        );
        Ok((reference, validated))
    }

    pub(crate) fn open(&self, scope: u32, reference: &ArtifactRef) -> Result<u32, ArtifactError> {
        let mut state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        self.require_scope(&state, scope)?;
        let stored = self.require_reference(&state, reference)?;
        if !stored.owners.contains(&self.scope_id) {
            return Err(ArtifactError::Denied);
        }
        if state.open_artifacts.len() >= MAX_OPEN_ARTIFACTS {
            return Err(ArtifactError::TooLarge);
        }
        let id = stored.reference.id.value.clone();
        let resource = next_resource(&mut state)?;
        state.open_artifacts.insert(resource, id);
        Ok(resource)
    }

    pub(crate) fn retain(&self, scope: u32, reference: &ArtifactRef) -> Result<(), ArtifactError> {
        let mut state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        self.require_scope(&state, scope)?;
        let stored = self.require_reference_mut(&mut state, reference)?;
        stored.owners.insert(self.scope_id.clone());
        Ok(())
    }

    pub(crate) fn release(&self, scope: u32, reference: &ArtifactRef) -> Result<(), ArtifactError> {
        let mut state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        self.require_scope(&state, scope)?;
        let id = reference.id.value.clone();
        let stored = self.require_reference_mut(&mut state, reference)?;
        stored.owners.remove(&self.scope_id);
        if stored.owners.is_empty() {
            state.artifacts.remove(&id);
            state.open_artifacts.retain(|_, open| open != &id);
        }
        Ok(())
    }

    pub(crate) fn info(&self, resource: u32) -> Option<ArtifactRef> {
        let state = self.state.lock().ok()?;
        let id = state.open_artifacts.get(&resource)?;
        state.artifacts.get(id).map(|stored| stored.reference.clone())
    }

    pub(crate) fn read(&self, resource: u32, offset: u64, max_bytes: u32) -> Result<ReadChunk, ArtifactError> {
        let state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        let stored = self.open_artifact(&state, resource)?;
        let start = usize::try_from(offset).map_err(|_| ArtifactError::InvalidRange)?;
        if start > stored.bytes.len() {
            return Err(ArtifactError::InvalidRange);
        }
        let end = start.saturating_add(max_bytes as usize).min(stored.bytes.len());
        Ok(ReadChunk {
            offset,
            bytes: stored.bytes[start..end].to_vec(),
            next_offset: end as u64,
            total_bytes: stored.bytes.len() as u64,
            end: end == stored.bytes.len(),
        })
    }

    pub(crate) fn search_text(
        &self,
        resource: u32,
        query: &str,
        start_offset: u64,
        limit: u32,
    ) -> Result<SearchPage, ArtifactError> {
        let state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        let stored = self.open_artifact(&state, resource)?;
        if stored.reference.format == Format::Binary {
            return Err(ArtifactError::InvalidFormat);
        }
        let text = std::str::from_utf8(&stored.bytes).map_err(|_| ArtifactError::InvalidFormat)?;
        let start = usize::try_from(start_offset).map_err(|_| ArtifactError::InvalidRange)?;
        if start > text.len() || !text.is_char_boundary(start) {
            return Err(ArtifactError::InvalidRange);
        }
        let limit = limit.min(MAX_SEARCH_HITS) as usize;
        let mut hits = Vec::new();
        let mut cursor = start;
        let mut line_cursor = 0;
        let mut line_number = 1;
        let mut next_offset = None;
        let mut remaining_text_bytes = MAX_ARTIFACT_BYTES;
        while !query.is_empty() {
            let Some(found) = text[cursor..].find(query) else {
                break;
            };
            let byte_offset = cursor + found;
            if hits.len() == limit {
                next_offset = Some(byte_offset as u64);
                break;
            }
            let line_text = line_at(text, byte_offset);
            let Some(remaining) = remaining_text_bytes.checked_sub(line_text.len()) else {
                next_offset = Some(byte_offset as u64);
                break;
            };
            remaining_text_bytes = remaining;
            #[cfg(test)]
            self.line_number_scan_bytes
                .fetch_add(byte_offset - line_cursor, Ordering::Relaxed);
            line_number += text[line_cursor..byte_offset]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count() as u64;
            line_cursor = byte_offset;
            hits.push(SearchHit {
                byte_offset: byte_offset as u64,
                line: line_number,
                text: line_text.to_owned(),
            });
            cursor = byte_offset + query.len();
        }
        Ok(SearchPage {
            hits,
            next_offset,
            truncated: next_offset.is_some(),
        })
    }

    pub(crate) fn drop_artifact(&self, resource: u32) {
        if let Ok(mut state) = self.state.lock() {
            state.open_artifacts.remove(&resource);
        }
    }

    /// # Errors
    ///
    /// [`ArtifactError::TooLarge`] above the artifact limit,
    /// [`ArtifactError::InvalidFormat`] when the bytes are not an image this
    /// host can measure, and the admission errors [`Self::put`] reports.
    pub(crate) fn capture_image(&self, scope: u32, bytes: Vec<u8>) -> Result<(ArtifactRef, u32, u32), ArtifactError> {
        if bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(ArtifactError::TooLarge);
        }
        let media_type =
            trogonai_harness_images::detect_media_type_from_bytes(&bytes).ok_or(ArtifactError::InvalidFormat)?;
        let (reference, (width, height)) = self.put_validated(
            scope,
            Payload::Binary(BinaryContent {
                media_type: media_type.to_owned(),
                data: bytes,
            }),
            Lifetime::Session,
            image_dimensions,
        )?;
        Ok((reference, width, height))
    }

    pub(crate) fn image(&self, scope: u32, reference: &ArtifactRef) -> Result<(ArtifactRef, u32, u32), ArtifactError> {
        let state = self.state.lock().map_err(|_| ArtifactError::Failed)?;
        self.require_scope(&state, scope)?;
        let stored = self.require_reference(&state, reference)?;
        if !stored.owners.contains(&self.scope_id) {
            return Err(ArtifactError::Denied);
        }
        let detected =
            trogonai_harness_images::detect_media_type_from_bytes(&stored.bytes).ok_or(ArtifactError::InvalidFormat)?;
        if detected != stored.reference.media_type {
            return Err(ArtifactError::InvalidFormat);
        }
        let (width, height) = image_dimensions(detected, &stored.bytes)?;
        Ok((stored.reference.clone(), width, height))
    }

    fn require_scope(&self, state: &State, resource: u32) -> Result<(), ArtifactError> {
        if state.scopes.contains(&resource) {
            Ok(())
        } else {
            Err(ArtifactError::Denied)
        }
    }

    fn require_reference<'a>(
        &self,
        state: &'a State,
        reference: &ArtifactRef,
    ) -> Result<&'a StoredArtifact, ArtifactError> {
        if reference.scope_id.value != self.scope_id {
            return Err(ArtifactError::Denied);
        }
        let stored = state
            .artifacts
            .get(&reference.id.value)
            .ok_or(ArtifactError::NotFound)?;
        if !same_reference(&stored.reference, reference) {
            return Err(ArtifactError::Conflict);
        }
        Ok(stored)
    }

    fn require_reference_mut<'a>(
        &self,
        state: &'a mut State,
        reference: &ArtifactRef,
    ) -> Result<&'a mut StoredArtifact, ArtifactError> {
        if reference.scope_id.value != self.scope_id {
            return Err(ArtifactError::Denied);
        }
        let stored = state
            .artifacts
            .get_mut(&reference.id.value)
            .ok_or(ArtifactError::NotFound)?;
        if !same_reference(&stored.reference, reference) {
            return Err(ArtifactError::Conflict);
        }
        Ok(stored)
    }

    fn open_artifact<'a>(&self, state: &'a State, resource: u32) -> Result<&'a StoredArtifact, ArtifactError> {
        let id = state.open_artifacts.get(&resource).ok_or(ArtifactError::NotFound)?;
        state.artifacts.get(id).ok_or(ArtifactError::NotFound)
    }
}

fn same_reference(left: &ArtifactRef, right: &ArtifactRef) -> bool {
    left.id.value == right.id.value
        && left.scope_id.value == right.scope_id.value
        && left.format == right.format
        && left.media_type == right.media_type
        && left.byte_length == right.byte_length
        && left.sha256 == right.sha256
        && left.expires_at_millis == right.expires_at_millis
}

fn next_resource(state: &mut State) -> Result<u32, ArtifactError> {
    state.next_resource = state.next_resource.checked_add(1).ok_or(ArtifactError::Failed)?;
    Ok(state.next_resource)
}

fn encode_payload(payload: Payload) -> Result<(Format, String, Vec<u8>), ArtifactError> {
    match payload {
        Payload::Binary(BinaryContent { media_type, data }) => Ok((Format::Binary, media_type, data)),
        Payload::RichContent(content) => {
            let values = content.into_iter().map(encode_content).collect::<Vec<_>>();
            let bytes = serde_json::to_vec(&object([
                ("type", Value::from("trogonai-rich-content-v1")),
                ("content", Value::Array(values)),
            ]))
            .map_err(|_| ArtifactError::Failed)?;
            Ok((
                Format::TrogonaiRichContentV1,
                "application/vnd.trogonstack.trogonai-rich-content+json".to_owned(),
                bytes,
            ))
        }
    }
}

fn encode_content(content: Content) -> Value {
    let value = match content.value {
        ContentValue::Text(text) => object([("type", Value::from("text")), ("text", Value::from(text))]),
        ContentValue::Json(json) => object([("type", Value::from("json")), ("json", Value::from(json))]),
        ContentValue::Image(binary) => encode_binary("image", binary),
        ContentValue::Audio(binary) => encode_binary("audio", binary),
        ContentValue::ResourceLink(link) => object([
            ("type", Value::from("resource-link")),
            ("uri", Value::from(link.uri)),
            ("name", Value::from(link.name)),
            ("title", Value::from(link.title)),
            ("description", Value::from(link.description)),
            ("mediaType", Value::from(link.media_type)),
            ("size", Value::from(link.size)),
            ("icons", Value::from(link.icons_json)),
        ]),
        ContentValue::Embedded(embedded) => object([
            ("type", Value::from("embedded-resource")),
            ("uri", Value::from(embedded.uri)),
            ("mediaType", Value::from(embedded.media_type)),
            (
                "data",
                Value::from(trogonai_harness_text::base64::encode(&embedded.data)),
            ),
            ("text", Value::from(embedded.text)),
        ]),
    };
    object([
        ("value", value),
        ("annotations", Value::from(content.annotations_json)),
        ("metadata", Value::from(content.metadata_json)),
    ])
}

fn encode_binary(kind: &str, binary: BinaryContent) -> Value {
    object([
        ("type", Value::from(kind)),
        ("mediaType", Value::from(binary.media_type)),
        ("data", Value::from(trogonai_harness_text::base64::encode(&binary.data))),
    ])
}

fn line_at(text: &str, offset: usize) -> &str {
    let start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |index| offset + index);
    &text[start..end]
}

fn image_dimensions(media_type: &str, bytes: &[u8]) -> Result<(u32, u32), ArtifactError> {
    match media_type {
        "image/png" if bytes.len() >= 24 => Ok((
            u32::from_be_bytes(bytes[16..20].try_into().expect("four bytes")),
            u32::from_be_bytes(bytes[20..24].try_into().expect("four bytes")),
        )),
        "image/gif" if bytes.len() >= 10 => Ok((
            u32::from(u16::from_le_bytes(bytes[6..8].try_into().expect("two bytes"))),
            u32::from(u16::from_le_bytes(bytes[8..10].try_into().expect("two bytes"))),
        )),
        "image/jpeg" => jpeg_dimensions(bytes),
        "image/webp" => webp_dimensions(bytes),
        _ => Err(ArtifactError::InvalidFormat),
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Result<(u32, u32), ArtifactError> {
    let mut at = 2usize;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xff {
            return Err(ArtifactError::InvalidFormat);
        }
        let marker = bytes[at + 1];
        at += 2;
        if matches!(marker, 0xd8 | 0xd9) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes(bytes[at..at + 2].try_into().expect("two bytes")));
        if length < 2 || at + length > bytes.len() {
            return Err(ArtifactError::InvalidFormat);
        }
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) && length >= 7 {
            let height = u16::from_be_bytes(bytes[at + 3..at + 5].try_into().expect("two bytes"));
            let width = u16::from_be_bytes(bytes[at + 5..at + 7].try_into().expect("two bytes"));
            return Ok((u32::from(width), u32::from(height)));
        }
        at += length;
    }
    Err(ArtifactError::InvalidFormat)
}

fn webp_dimensions(bytes: &[u8]) -> Result<(u32, u32), ArtifactError> {
    if bytes.len() < 30 || &bytes[12..16] != b"VP8X" {
        return Err(ArtifactError::InvalidFormat);
    }
    let width = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
    let height = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
    Ok((width, height))
}

#[cfg(test)]
mod tests;
