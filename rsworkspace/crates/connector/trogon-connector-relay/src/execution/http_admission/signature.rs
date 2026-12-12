use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::Signature;
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::access::v1alpha1::ProxyRequestContext;

use super::super::journaled_http::AdmittedHttpBinding;
use super::attested_key::AttestedConfirmationKey;
use super::context::ContextDecoder;
use super::error::HttpProofError;
use super::{HttpAdmissionRequest, VerifiedHttpInvocation};

/// The signature-bound parts of a request, before the grant key is known.
pub(crate) struct ParsedRequest {
    input: SignatureInput,
    signature: Signature,
    base: String,
    context: ProxyRequestContext,
}

impl ParsedRequest {
    pub(crate) const fn context(&self) -> &ProxyRequestContext {
        &self.context
    }
}

/// Parses the signed context so the caller can resolve the grant and key it
/// names, then verifies the signature with that key.
pub(crate) fn parse_request(
    request: &HttpAdmissionRequest<'_>,
    context_decoder: &ContextDecoder,
) -> Result<ParsedRequest, HttpProofError> {
    let headers = NormalizedHeaders::parse(request.headers)?;
    let input = SignatureInput::parse(
        headers
            .get(SIGNATURE_INPUT_HEADER)
            .ok_or(HttpProofError::MissingHeader("Signature-Input"))?,
    )?;
    let signature = parse_signature(
        headers
            .get(SIGNATURE_HEADER)
            .ok_or(HttpProofError::MissingHeader("Signature"))?,
    )?;

    let base = build_signature_base(request, &headers, &input)?;
    let context = context_decoder.decode_header(
        headers
            .get(CONNECTION_CONTEXT_HEADER)
            .ok_or(HttpProofError::UnsignedComponent)?,
    )?;
    if context.invocation_id.as_option().is_none() || context.binding_ref.as_option().is_none() {
        return Err(HttpProofError::ContextMissingField);
    }
    Ok(ParsedRequest {
        input,
        signature,
        base,
        context,
    })
}

pub(crate) fn verify_parsed(
    request: &HttpAdmissionRequest<'_>,
    parsed: ParsedRequest,
    key: &AttestedConfirmationKey,
    binding: &AdmittedHttpBinding,
    grant_expires_at: i64,
    now: i64,
) -> Result<VerifiedHttpInvocation, HttpProofError> {
    let ParsedRequest {
        input,
        signature,
        base,
        context,
    } = parsed;
    if !key.verify(base.as_bytes(), &signature) {
        return Err(HttpProofError::SignatureInvalid);
    }
    let headers = NormalizedHeaders::parse(request.headers)?;
    verify_coverage(&headers, &input)?;
    if input.algorithm != "ed25519" {
        return Err(HttpProofError::AlgorithmRejected);
    }
    if input.key_id != key.key_id() {
        return Err(HttpProofError::KeyIdMismatch);
    }
    check_freshness(&input, now, grant_expires_at)?;
    verify_content_digest(&headers, request.body)?;
    let invocation_id = context
        .invocation_id
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    let binding_ref = context
        .binding_ref
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    if input.nonce != invocation_id.value {
        return Err(HttpProofError::NonceMismatch);
    }
    if binding_ref.grant_ref.as_option() != Some(binding.grant())
        || binding_ref.binding_id.as_option() != Some(binding.binding_id())
    {
        return Err(HttpProofError::GrantBindingMismatch);
    }
    validate_method(request.method)?;
    validate_target(request.target_uri, &binding.binding().relay_origin)?;
    verify_transport_profile(&headers)?;
    Ok(VerifiedHttpInvocation::new(context, binding.clone()))
}

struct NormalizedHeaders {
    fields: Vec<(String, String)>,
}

impl NormalizedHeaders {
    fn parse(raw: &[(String, String)]) -> Result<Self, HttpProofError> {
        let mut fields: Vec<(String, String)> = Vec::with_capacity(raw.len());
        for (name, value) in raw {
            let name = name.to_ascii_lowercase();
            if name.is_empty() || !name.bytes().all(is_field_name_byte) {
                return Err(HttpProofError::HeaderFormat);
            }
            if value.bytes().any(|byte| matches!(byte, b'\r' | b'\n')) {
                return Err(HttpProofError::HeaderFormat);
            }
            if fields.iter().any(|(existing, _)| existing == &name) {
                return Err(HttpProofError::DuplicateHeader(name));
            }
            fields.push((name, value.trim_matches([' ', '\t']).to_owned()));
        }
        Ok(Self { fields })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.fields.iter().map(|(name, _)| name.as_str())
    }
}

fn is_field_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
        )
}

struct SignatureInput {
    components: Vec<String>,
    created: i64,
    expires: i64,
    nonce: String,
    key_id: String,
    algorithm: String,
    serialized: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ParameterValue {
    Integer(i64),
    String(String),
}

impl SignatureInput {
    fn parse(raw: &str) -> Result<Self, HttpProofError> {
        let raw = raw.trim_matches([' ', '\t']);
        let rest = raw
            .strip_prefix("connection=")
            .ok_or(HttpProofError::SignatureInputFormat)?;
        if !rest.starts_with('(') {
            return Err(HttpProofError::SignatureInputFormat);
        }
        let close = rest.find(')').ok_or(HttpProofError::SignatureInputFormat)?;
        let components = parse_components(&rest[1..close])?;
        let parameters = parse_parameters(&rest[close + 1..])?;

        let mut created = None;
        let mut expires = None;
        let mut nonce = None;
        let mut key_id = None;
        let mut algorithm = None;
        for (key, value) in &parameters {
            match (*key, value) {
                ("created", ParameterValue::Integer(value)) => created = Some(*value),
                ("expires", ParameterValue::Integer(value)) => expires = Some(*value),
                ("nonce", ParameterValue::String(value)) => nonce = Some(value.clone()),
                ("keyid", ParameterValue::String(value)) => key_id = Some(value.clone()),
                ("alg", ParameterValue::String(value)) => algorithm = Some(value.clone()),
                _ => return Err(HttpProofError::SignatureInputFormat),
            }
        }
        Ok(Self {
            components,
            created: created.ok_or(HttpProofError::SignatureInputFormat)?,
            expires: expires.ok_or(HttpProofError::SignatureInputFormat)?,
            nonce: nonce.ok_or(HttpProofError::SignatureInputFormat)?,
            key_id: key_id.ok_or(HttpProofError::SignatureInputFormat)?,
            algorithm: algorithm.ok_or(HttpProofError::SignatureInputFormat)?,
            serialized: rest.to_owned(),
        })
    }
}

fn parse_components(inner: &str) -> Result<Vec<String>, HttpProofError> {
    let bytes = inner.as_bytes();
    let mut components: Vec<String> = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] != b'"' {
            return Err(HttpProofError::SignatureInputFormat);
        }
        let start = offset + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'"' {
            end += 1;
        }
        if end >= bytes.len() {
            return Err(HttpProofError::SignatureInputFormat);
        }
        let component = &inner[start..end];
        if !is_component_identifier(component) || components.iter().any(|seen| seen == component) {
            return Err(HttpProofError::SignatureInputFormat);
        }
        components.push(component.to_owned());
        offset = end + 1;
        if offset == bytes.len() {
            break;
        }
        if bytes[offset] != b' ' {
            return Err(HttpProofError::SignatureInputFormat);
        }
        offset += 1;
        if offset == bytes.len() {
            break;
        }
    }
    if components.is_empty() {
        return Err(HttpProofError::SignatureInputFormat);
    }
    Ok(components)
}

fn is_component_identifier(component: &str) -> bool {
    !component.is_empty()
        && component
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'@' | b'-'))
}

fn parse_parameters(mut input: &str) -> Result<Vec<(&str, ParameterValue)>, HttpProofError> {
    let mut parameters: Vec<(&str, ParameterValue)> = Vec::new();
    while !input.is_empty() {
        input = input.strip_prefix(';').ok_or(HttpProofError::SignatureInputFormat)?;
        let equals = input.find('=').ok_or(HttpProofError::SignatureInputFormat)?;
        let key = &input[..equals];
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Err(HttpProofError::SignatureInputFormat);
        }
        let rest = &input[equals + 1..];
        let (value, consumed) = if let Some(after_quote) = rest.strip_prefix('"') {
            let end = after_quote.find('"').ok_or(HttpProofError::SignatureInputFormat)?;
            let value = &after_quote[..end];
            if value.contains('\\') {
                return Err(HttpProofError::SignatureInputFormat);
            }
            (ParameterValue::String(value.to_owned()), end + 2)
        } else {
            let end = rest.find(';').unwrap_or(rest.len());
            let digits = &rest[..end];
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(HttpProofError::SignatureInputFormat);
            }
            let number = digits
                .parse::<i64>()
                .map_err(|_| HttpProofError::SignatureInputFormat)?;
            (ParameterValue::Integer(number), end)
        };
        if parameters.iter().any(|(seen, _)| *seen == key) {
            return Err(HttpProofError::SignatureInputFormat);
        }
        parameters.push((key, value));
        input = &rest[consumed..];
    }
    Ok(parameters)
}

fn parse_signature(raw: &str) -> Result<Signature, HttpProofError> {
    let encoded = raw
        .strip_prefix("connection=:")
        .and_then(|rest| rest.strip_suffix(':'))
        .ok_or(HttpProofError::SignatureFormat)?;
    let bytes = STANDARD.decode(encoded).map_err(|_| HttpProofError::SignatureFormat)?;
    if STANDARD.encode(&bytes) != encoded {
        return Err(HttpProofError::SignatureFormat);
    }
    Signature::from_slice(&bytes).map_err(|_| HttpProofError::SignatureFormat)
}

fn build_signature_base(
    request: &HttpAdmissionRequest<'_>,
    headers: &NormalizedHeaders,
    input: &SignatureInput,
) -> Result<String, HttpProofError> {
    let mut base = String::new();
    for component in &input.components {
        let value = component_value(request, headers, component)?;
        base.push('"');
        base.push_str(component);
        base.push_str("\": ");
        base.push_str(&value);
        base.push('\n');
    }
    base.push_str("\"@signature-params\": ");
    base.push_str(&input.serialized);
    Ok(base)
}

fn component_value(
    request: &HttpAdmissionRequest<'_>,
    headers: &NormalizedHeaders,
    component: &str,
) -> Result<String, HttpProofError> {
    match component {
        "@method" => Ok(request.method.to_ascii_uppercase()),
        "@target-uri" => Ok(request.target_uri.to_owned()),
        SIGNATURE_HEADER | SIGNATURE_INPUT_HEADER => Err(HttpProofError::UnsignedComponent),
        _ if component.starts_with('@') => Err(HttpProofError::UnsignedComponent),
        _ => headers
            .get(component)
            .map(normalize_field_value)
            .ok_or(HttpProofError::UnsignedComponent),
    }
}

fn normalize_field_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn verify_coverage(headers: &NormalizedHeaders, input: &SignatureInput) -> Result<(), HttpProofError> {
    for required in REQUIRED_COMPONENTS {
        if !input.components.iter().any(|component| component == required) {
            return Err(HttpProofError::UnsignedComponent);
        }
    }
    for name in headers.names() {
        if name == SIGNATURE_HEADER || name == SIGNATURE_INPUT_HEADER {
            continue;
        }
        if !input.components.iter().any(|component| component == name) {
            return Err(HttpProofError::UnsignedComponent);
        }
    }
    if input
        .components
        .iter()
        .any(|component| component == SIGNATURE_HEADER || component == SIGNATURE_INPUT_HEADER)
    {
        return Err(HttpProofError::UnsignedComponent);
    }
    Ok(())
}

fn check_freshness(input: &SignatureInput, now: i64, grant_expires_at: i64) -> Result<(), HttpProofError> {
    if input.created > now {
        return Err(HttpProofError::ProofFuture);
    }
    if input.expires <= now {
        return Err(HttpProofError::ProofExpired);
    }
    let lifetime = input
        .expires
        .checked_sub(input.created)
        .ok_or(HttpProofError::ProofLifetime)?;
    if lifetime <= 0 || lifetime > MAX_PROOF_LIFETIME_SECS {
        return Err(HttpProofError::ProofLifetime);
    }
    if input.expires > grant_expires_at {
        return Err(HttpProofError::GrantExpiry);
    }
    Ok(())
}

fn verify_content_digest(headers: &NormalizedHeaders, body: &[u8]) -> Result<(), HttpProofError> {
    let raw = headers
        .get(CONTENT_DIGEST_HEADER)
        .ok_or(HttpProofError::ContentDigestFormat)?;
    let encoded = raw
        .strip_prefix("sha-256=:")
        .and_then(|rest| rest.strip_suffix(':'))
        .ok_or(HttpProofError::ContentDigestFormat)?;
    let supplied = STANDARD
        .decode(encoded)
        .map_err(|_| HttpProofError::ContentDigestFormat)?;
    if supplied.len() != 32 || STANDARD.encode(&supplied) != encoded {
        return Err(HttpProofError::ContentDigestFormat);
    }
    let actual = Sha256::digest(body);
    if supplied.as_slice() != actual.as_slice() {
        return Err(HttpProofError::BodyDigestMismatch);
    }
    Ok(())
}

fn validate_method(method: &str) -> Result<(), HttpProofError> {
    if matches!(method, "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS") {
        Ok(())
    } else {
        Err(HttpProofError::UnsupportedMethod)
    }
}

fn validate_target(target_uri: &str, relay_origin: &str) -> Result<(), HttpProofError> {
    let prefix = format!("{relay_origin}{RELAY_PATH_PREFIX}");
    let rest = target_uri
        .strip_prefix(&prefix)
        .ok_or(HttpProofError::InvalidTargetUri)?;
    if !rest.starts_with('/') || target_uri.contains('#') {
        return Err(HttpProofError::InvalidTargetUri);
    }
    let path = rest.split('?').next().unwrap_or("");
    if path.contains('\\') || path.contains("//") {
        return Err(HttpProofError::InvalidTargetUri);
    }
    if path.split('/').any(|segment| segment == "." || segment == "..") {
        return Err(HttpProofError::InvalidTargetUri);
    }
    validate_percent_escapes(path)?;
    Ok(())
}

fn validate_percent_escapes(path: &str) -> Result<(), HttpProofError> {
    let bytes = path.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] != b'%' {
            offset += 1;
            continue;
        }
        let high = hex_value(bytes.get(offset + 1).copied()).ok_or(HttpProofError::InvalidTargetUri)?;
        let low = hex_value(bytes.get(offset + 2).copied()).ok_or(HttpProofError::InvalidTargetUri)?;
        if matches!((high << 4) | low, b'/' | b'\\' | b'.') {
            return Err(HttpProofError::InvalidTargetUri);
        }
        offset += 3;
    }
    Ok(())
}

fn hex_value(byte: Option<u8>) -> Option<u8> {
    match byte? {
        b'0'..=b'9' => Some(byte? - b'0'),
        b'a'..=b'f' => Some(byte? - b'a' + 10),
        b'A'..=b'F' => Some(byte? - b'A' + 10),
        _ => None,
    }
}

fn verify_transport_profile(headers: &NormalizedHeaders) -> Result<(), HttpProofError> {
    if headers.get(ACCEPT_ENCODING_HEADER) != Some("identity") {
        return Err(HttpProofError::TransportProfileRejected);
    }
    if headers.get(CONTENT_ENCODING_HEADER).is_some() {
        return Err(HttpProofError::TransportProfileRejected);
    }
    Ok(())
}

mod constants;
pub(crate) use constants::ACCEPT_ENCODING_HEADER;
pub(crate) use constants::CONNECTION_CONTEXT_HEADER;
pub(crate) use constants::CONTENT_DIGEST_HEADER;
pub(crate) use constants::CONTENT_ENCODING_HEADER;
pub(crate) use constants::MAX_PROOF_LIFETIME_SECS;
pub(crate) use constants::RELAY_PATH_PREFIX;
use constants::REQUIRED_COMPONENTS;
pub(crate) use constants::SIGNATURE_HEADER;
pub(crate) use constants::SIGNATURE_INPUT_HEADER;
