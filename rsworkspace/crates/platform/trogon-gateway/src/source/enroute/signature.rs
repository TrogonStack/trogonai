use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::Signature;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::EnrouteEndpoint;
use super::EnrouteHookKey;

/// The only component list a hook may cover. A library verifies whatever list a request names,
/// so a signature over fewer components would verify and leave the body or the target unbound.
const COMPONENTS: &str = r#"("@method" "@authority" "@path" "content-digest")"#;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SignatureError {
    #[error("Signature-Input is malformed")]
    MalformedInput,
    #[error("Signature-Input covers a component list other than the required one")]
    WrongComponents,
    #[error("Signature-Input has no created timestamp")]
    MissingCreated,
    #[error("Signature-Input has no keyid")]
    MissingKeyId,
    #[error("Signature-Input names an algorithm other than ed25519")]
    UnsupportedAlgorithm,
    #[error("created is outside the allowed clock skew")]
    Stale,
    #[error("keyid matches no configured key")]
    UnknownKey,
    #[error("Content-Digest has no sha-256 entry")]
    MissingDigest,
    #[error("Content-Digest does not match the body")]
    DigestMismatch,
    #[error("Signature is malformed")]
    MalformedSignature,
    #[error("signature does not verify")]
    BadSignature,
}

/// The three signature headers as they arrived, unmodified.
#[derive(Debug, Clone, Copy)]
pub struct SignedHeaders<'a> {
    pub content_digest: &'a str,
    pub signature_input: &'a str,
    pub signature: &'a str,
}

struct Parsed<'a> {
    label: &'a str,
    params: &'a str,
    created: u64,
    key_id: &'a str,
}

fn parse_input(input: &str) -> Result<Parsed<'_>, SignatureError> {
    let input = input.trim();
    // A second member is a second signature, which this endpoint does not accept.
    if input.contains(',') {
        return Err(SignatureError::MalformedInput);
    }
    let (label, params) = input.split_once('=').ok_or(SignatureError::MalformedInput)?;
    if label.is_empty()
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SignatureError::MalformedInput);
    }
    let after_components = match params.strip_prefix(COMPONENTS) {
        Some(rest) if rest.is_empty() || rest.starts_with(';') => rest,
        _ if params.starts_with('(') => return Err(SignatureError::WrongComponents),
        _ => return Err(SignatureError::MalformedInput),
    };

    let mut created = None;
    let mut key_id = None;
    for item in after_components.split(';').skip(1) {
        let (name, value) = item.split_once('=').ok_or(SignatureError::MalformedInput)?;
        match name {
            "created" => {
                if created.is_some() {
                    return Err(SignatureError::MalformedInput);
                }
                created = Some(value.parse::<u64>().map_err(|_| SignatureError::MalformedInput)?);
            }
            "keyid" => {
                if key_id.is_some() {
                    return Err(SignatureError::MalformedInput);
                }
                key_id = Some(unquote(value)?);
            }
            "alg" if unquote(value)? != "ed25519" => return Err(SignatureError::UnsupportedAlgorithm),
            _ => {}
        }
    }
    Ok(Parsed {
        label,
        params,
        created: created.ok_or(SignatureError::MissingCreated)?,
        key_id: key_id.ok_or(SignatureError::MissingKeyId)?,
    })
}

fn unquote(value: &str) -> Result<&str, SignatureError> {
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .filter(|inner| !inner.contains('"'))
        .ok_or(SignatureError::MalformedInput)
}

/// The base64 inside an RFC 8941 byte sequence, `:<base64>:`.
fn byte_sequence(value: &str) -> Option<&str> {
    value.trim().strip_prefix(':')?.strip_suffix(':')
}

fn sha256_entry(content_digest: &str) -> Option<&str> {
    content_digest.split(',').find_map(|entry| {
        let (algorithm, value) = entry.trim().split_once('=')?;
        algorithm
            .eq_ignore_ascii_case("sha-256")
            .then(|| byte_sequence(value))?
    })
}

/// Verifies an Enroute hook request, RFC 9421 Ed25519 plus RFC 9530 `Content-Digest`.
///
/// The signature base is built from the configured `endpoint`, never from the delivered `Host`
/// or path. `Content-Digest` is checked against `body` independently, because the signature only
/// covers the header and a signature library does not look at the body.
pub fn verify(
    headers: SignedHeaders<'_>,
    endpoint: &EnrouteEndpoint,
    keys: &[EnrouteHookKey],
    body: &[u8],
    now: SystemTime,
    tolerance: Duration,
) -> Result<(), SignatureError> {
    let parsed = parse_input(headers.signature_input)?;

    let created_at = UNIX_EPOCH
        .checked_add(Duration::from_secs(parsed.created))
        .ok_or(SignatureError::Stale)?;
    let skew = match now.duration_since(created_at) {
        Ok(elapsed) => elapsed,
        Err(early) => early.duration(),
    };
    if skew > tolerance {
        return Err(SignatureError::Stale);
    }

    let key = keys
        .iter()
        .find(|key| key.key_id() == parsed.key_id)
        .ok_or(SignatureError::UnknownKey)?;

    let claimed = sha256_entry(headers.content_digest).ok_or(SignatureError::MissingDigest)?;
    let claimed = STANDARD.decode(claimed).map_err(|_| SignatureError::MissingDigest)?;
    let actual = Sha256::digest(body);
    if !bool::from(claimed.as_slice().ct_eq(actual.as_slice())) {
        return Err(SignatureError::DigestMismatch);
    }

    let signature_value = headers
        .signature
        .trim()
        .strip_prefix(parsed.label)
        .and_then(|rest| rest.strip_prefix('='))
        .and_then(byte_sequence)
        .ok_or(SignatureError::MalformedSignature)?;
    let signature_bytes = STANDARD
        .decode(signature_value)
        .map_err(|_| SignatureError::MalformedSignature)?;
    let signature = Signature::from_slice(&signature_bytes).map_err(|_| SignatureError::MalformedSignature)?;

    let base = format!(
        "\"@method\": POST\n\"@authority\": {}\n\"@path\": {}\n\"content-digest\": {}\n\"@signature-params\": {}",
        endpoint.authority(),
        endpoint.path(),
        headers.content_digest,
        parsed.params,
    );
    key.verifying_key()
        .verify_strict(base.as_bytes(), &signature)
        .map_err(|_| SignatureError::BadSignature)
}

#[cfg(test)]
mod tests;
