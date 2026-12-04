//! Durable component session envelopes and bounded image snapshots.

use std::collections::BTreeMap;

/// Encodes component history with durable locators for captured host artifacts.
///
/// Artifact handles expire with their host. Only the persisted copy is projected;
/// the running guest keeps its capture handle until it releases the artifact.
///
/// # Errors
/// Returns an error when an attachment cannot name a canonical snapshot or the
/// resulting durable state is invalid.
pub fn encode_component_state(
    state: &crate::durable_state::DurableSessionState,
) -> Result<String, crate::stored_session::SessionFormatError> {
    let mut durable = state.clone();
    for turn in durable.history.turns_mut() {
        if let Some(user) = turn.user_mut() {
            for image in &mut user.images {
                if image.snapshot_path.as_deref().is_some_and(|path| {
                    path.starts_with("trogonai-artifact:")
                        || path.starts_with("(embedded session, no native filesystem)/")
                }) {
                    let leaf = crate::SnapshotLeaf::of(image)?;
                    image.snapshot_path = Some(format!("images/{}", leaf.as_str()));
                }
            }
        }
    }
    let mut encoded = String::new();
    crate::durable_state_codec::encode_state(&mut encoded, &durable)?;
    Ok(encoded)
}

/// One image a restored session's turn still names that could not be
/// brought back, bounded to that single image rather than the whole load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRestoreNotice {
    /// The digest the turn's `ImageAttachment` still carries.
    pub sha256_hex: String,
    /// Why this one image's bytes did not come back.
    pub reason: &'static str,
}

#[derive(serde::Serialize)]
struct SessionEnvelope<'a> {
    state: &'a str,
    images: &'a serde_json::Map<String, serde_json::Value>,
}

/// Wraps durable state text and the image bytes a wasm session's turns
/// attached, so an embedder's opaque session record can carry both without
/// the shared durable-state codec ever seeing bytes it
/// was not built to carry.
///
/// `dropped` names images whose digest a turn still carries but whose bytes
/// were turned away by [`cap_session_images`]: each gets a `null` entry
/// instead of being left out of the map entirely, so decoding can tell "this
/// image was never offered" apart from "this image's bytes did not fit" and
/// raise the latter as a notice rather than restoring the session as if the
/// image had never existed.
pub fn encode_session_envelope(state_json: &str, images: &BTreeMap<String, Vec<u8>>, dropped: &[String]) -> String {
    let mut image_map = serde_json::Map::new();
    for (sha256_hex, bytes) in images {
        image_map.insert(
            sha256_hex.clone(),
            serde_json::Value::String(trogonai_harness_text::base64::encode(bytes)),
        );
    }
    for sha256_hex in dropped {
        image_map.insert(sha256_hex.clone(), serde_json::Value::Null);
    }
    serde_json::to_value(SessionEnvelope {
        state: state_json,
        images: &image_map,
    })
    .expect("a session envelope serializes as plain strings")
    .to_string()
}

/// Splits a turn-ordered sequence of resolved images into what fits within
/// `max_total_bytes` and what had to be dropped.
///
/// Images are kept newest first (the input is oldest turn first) until the
/// running total would exceed the budget; from that point on, every older
/// image is dropped whole, by digest, never truncated mid-image. A single
/// image that alone exceeds the budget is dropped in full, the same as any
/// other overage. The dropped digests come back oldest first.
pub fn cap_session_images(
    ordered: impl DoubleEndedIterator<Item = (String, Vec<u8>)>,
    max_total_bytes: usize,
) -> (BTreeMap<String, Vec<u8>>, Vec<String>) {
    let mut kept = BTreeMap::new();
    let mut dropped = Vec::new();
    let mut total = 0_usize;
    let mut over_budget = false;
    for (sha256_hex, bytes) in ordered.rev() {
        if kept.contains_key(&sha256_hex) {
            continue;
        }
        if over_budget {
            dropped.push(sha256_hex);
            continue;
        }
        let next_total = total.saturating_add(bytes.len());
        if next_total > max_total_bytes {
            over_budget = true;
            dropped.push(sha256_hex);
            continue;
        }
        total = next_total;
        kept.insert(sha256_hex, bytes);
    }
    dropped.reverse();
    (kept, dropped)
}

/// Reads `text` as a session envelope, falling back to treating it as bare
/// durable-state text written before images were carried alongside it.
///
/// A corrupt or wrongly keyed image entry is recorded as a notice and left out
/// of the returned bytes; it never fails the read of the state itself.
pub fn decode_session_envelope(text: &str) -> (String, BTreeMap<String, Vec<u8>>, Vec<ImageRestoreNotice>) {
    let Ok(serde_json::Value::Object(envelope)) = serde_json::from_str::<serde_json::Value>(text) else {
        return (text.to_owned(), BTreeMap::new(), Vec::new());
    };
    let Some(state) = envelope.get("state").and_then(serde_json::Value::as_str) else {
        return (text.to_owned(), BTreeMap::new(), Vec::new());
    };
    let mut images = BTreeMap::new();
    let mut notices = Vec::new();
    if let Some(entries) = envelope.get("images").and_then(serde_json::Value::as_object) {
        for (sha256_hex, encoded) in entries {
            let valid_digest = sha256_hex.len() == 64 && sha256_hex.bytes().all(|byte| byte.is_ascii_hexdigit());
            if !valid_digest {
                notices.push(ImageRestoreNotice {
                    sha256_hex: sha256_hex.clone(),
                    reason: "the image digest was malformed",
                });
                continue;
            }
            if encoded.is_null() {
                notices.push(ImageRestoreNotice {
                    sha256_hex: sha256_hex.clone(),
                    reason: trogonai_harness_images::badge::IMAGE_MISSING_NOTICE,
                });
                continue;
            }
            let Some(encoded) = encoded.as_str() else {
                notices.push(ImageRestoreNotice {
                    sha256_hex: sha256_hex.clone(),
                    reason: "the image record was not text",
                });
                continue;
            };
            match trogonai_harness_text::base64::decode(encoded) {
                Ok(bytes) => {
                    images.insert(sha256_hex.clone(), bytes);
                }
                Err(_) => notices.push(ImageRestoreNotice {
                    sha256_hex: sha256_hex.clone(),
                    reason: "the image bytes were not valid base64",
                }),
            }
        }
    }
    (state.to_owned(), images, notices)
}
