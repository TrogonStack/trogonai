//! The digest-pinned Linear GraphQL response policy.
//!
//! This is the runtime half of the declarative policy in
//! `linear-response-policy-v1.json`. Admission accepts only the exact policy
//! id, version, and SHA-256 digest of those reviewed bytes; an unknown id,
//! missing policy, or digest mismatch refuses rather than falling back to
//! generic status/body inference. Provider responses are validated as bounded
//! strict JSON objects and are released with their original status, headers,
//! and body bytes.

use std::cell::Cell;
use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD as BASE64_URL_SAFE_NO_PAD};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::catalog::v1alpha1::ResponsePolicyRef;
use trogonai_proto::connections::types::v1alpha1::ProxyBinding;
use zeroize::Zeroizing;

pub(super) fn requires_linear_policy(binding: &ProxyBinding) -> bool {
    binding.upstream.as_option().is_some_and(|upstream| {
        upstream
            .host
            .trim_end_matches('.')
            .eq_ignore_ascii_case("api.linear.app")
    })
}

pub const LINEAR_RESPONSE_POLICY_ID: &str = "linear-graphql-json-v1";
pub const LINEAR_RESPONSE_POLICY_VERSION: u32 = 1;
pub const LINEAR_RESPONSE_POLICY_SHA256_BASE64: &str = "3HjLE/VZR9V0Oue3Dm5U3wqEWK7OTSuMBYb9SaUQ3R0=";
pub const LINEAR_RESPONSE_POLICY_SHA256: [u8; 32] = [
    0xdc, 0x78, 0xcb, 0x13, 0xf5, 0x59, 0x47, 0xd5, 0x74, 0x3a, 0xe7, 0xb7, 0x0e, 0x6e, 0x54, 0xdf, 0x0a, 0x84, 0x58,
    0xae, 0xce, 0x4d, 0x2b, 0x8c, 0x05, 0x86, 0xfd, 0x49, 0xa5, 0x10, 0xdd, 0x1d,
];
pub const LINEAR_RESPONSE_POLICY_BYTES: &[u8] =
    include_bytes!("../../../../../../docs/public/connector-fixtures/linear-response-policy-v1.json");

pub const LINEAR_REQUEST_MEDIA_TYPE: &str = "application/json";
pub const LINEAR_REQUEST_METHOD: &str = "POST";
pub const LINEAR_REQUEST_PATH: &str = "/graphql";
pub const LINEAR_RESPONSE_MEDIA_TYPES: [&str; 2] = ["application/json", "application/graphql-response+json"];
pub const LINEAR_MAX_JSON_DEPTH: usize = 32;

pub type ResponseHeaderFields = Vec<(String, Vec<u8>)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialScanForm {
    LiteralHeaderValues,
    DecodedJsonStrings,
    Base64StandardPadded,
    Base64UrlUnpadded,
    PercentEncodedUppercase,
    PercentEncodedLowercase,
}

impl CredentialScanForm {
    pub const ALL: [Self; 6] = [
        Self::LiteralHeaderValues,
        Self::DecodedJsonStrings,
        Self::Base64StandardPadded,
        Self::Base64UrlUnpadded,
        Self::PercentEncodedUppercase,
        Self::PercentEncodedLowercase,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LiteralHeaderValues => "literal_header_values",
            Self::DecodedJsonStrings => "decoded_json_strings",
            Self::Base64StandardPadded => "base64_standard_padded",
            Self::Base64UrlUnpadded => "base64_url_unpadded",
            Self::PercentEncodedUppercase => "percent_encoded_uppercase",
            Self::PercentEncodedLowercase => "percent_encoded_lowercase",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinearProviderObservation {
    AuthenticationObservationOnly,
    AuthorizationObservationOnly,
    RateLimited,
    PreserveWithoutAuthorityInference,
    ReconnectRequired,
}

impl LinearProviderObservation {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthenticationObservationOnly => "AUTHENTICATION_OBSERVATION_ONLY",
            Self::AuthorizationObservationOnly => "AUTHORIZATION_OBSERVATION_ONLY",
            Self::RateLimited => "RATE_LIMITED",
            Self::PreserveWithoutAuthorityInference => "PRESERVE_WITHOUT_AUTHORITY_INFERENCE",
            Self::ReconnectRequired => "RECONNECT_REQUIRED",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LinearResponsePolicyError {
    #[error("the connector profile does not register a response policy")]
    MissingPolicy,
    #[error("the response policy id is not supported by this runtime")]
    UnknownPolicyId,
    #[error("the response policy digest is malformed")]
    InvalidPolicyDigest,
    #[error("the response policy digest does not match the pinned Linear policy")]
    DigestMismatch,
    #[error("the registered response policy is not valid strict bounded JSON")]
    InvalidPolicyDocument,
    #[error("the registered response policy version is not supported")]
    UnsupportedPolicyVersion,
    #[error("the request method is not permitted by the pinned Linear policy")]
    RequestMethod,
    #[error("the request path is not permitted by the pinned Linear policy")]
    RequestPath,
    #[error("the request media type is not permitted by the pinned Linear policy")]
    RequestMediaType,
    #[error("the response media type is not permitted by the pinned Linear policy")]
    ResponseMediaType,
    #[error("the response content coding is not permitted by the pinned Linear policy")]
    ResponseContentEncoding,
    #[error("the provider response is not valid JSON")]
    InvalidJson,
    #[error("the provider response repeats a JSON object member")]
    DuplicateMember,
    #[error("the provider response exceeds the pinned JSON depth bound")]
    DepthExceeded,
    #[error("the provider response JSON root is not an object")]
    RootNotObject,
    #[error("the provider response echoed credential material")]
    CredentialEcho,
}

impl LinearResponsePolicyError {
    #[must_use]
    pub const fn is_admission_refusal(&self) -> bool {
        matches!(
            self,
            Self::MissingPolicy
                | Self::UnknownPolicyId
                | Self::InvalidPolicyDigest
                | Self::DigestMismatch
                | Self::InvalidPolicyDocument
                | Self::UnsupportedPolicyVersion
        )
    }

    #[must_use]
    pub const fn is_request_refusal(&self) -> bool {
        matches!(self, Self::RequestMethod | Self::RequestPath | Self::RequestMediaType)
    }

    #[must_use]
    pub const fn is_pre_dispatch(&self) -> bool {
        self.is_admission_refusal() || self.is_request_refusal()
    }

    #[must_use]
    pub const fn is_response_rejection(&self) -> bool {
        matches!(
            self,
            Self::ResponseMediaType
                | Self::ResponseContentEncoding
                | Self::InvalidJson
                | Self::DuplicateMember
                | Self::DepthExceeded
                | Self::RootNotObject
                | Self::CredentialEcho
        )
    }
}

/// The only supported Linear response policy, bound to its reviewed bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LinearResponsePolicy {
    request_media_type: &'static str,
    request_method: &'static str,
    request_path: &'static str,
    body_sensitive_authorization: bool,
    response_media_types: &'static [&'static str],
    max_json_depth: usize,
    credential_scan: &'static [CredentialScanForm],
}

impl LinearResponsePolicy {
    const PINNED: Self = Self {
        request_media_type: LINEAR_REQUEST_MEDIA_TYPE,
        request_method: LINEAR_REQUEST_METHOD,
        request_path: LINEAR_REQUEST_PATH,
        body_sensitive_authorization: false,
        response_media_types: &LINEAR_RESPONSE_MEDIA_TYPES,
        max_json_depth: LINEAR_MAX_JSON_DEPTH,
        credential_scan: &CredentialScanForm::ALL,
    };

    /// The compiled implementation of the pinned policy.
    #[must_use]
    pub const fn pinned() -> Self {
        Self::PINNED
    }

    #[must_use]
    pub const fn policy_id(&self) -> &'static str {
        LINEAR_RESPONSE_POLICY_ID
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        LINEAR_RESPONSE_POLICY_VERSION
    }

    #[must_use]
    pub const fn digest_sha256(&self) -> [u8; 32] {
        LINEAR_RESPONSE_POLICY_SHA256
    }

    #[must_use]
    pub const fn request_media_type(&self) -> &'static str {
        self.request_media_type
    }

    #[must_use]
    pub const fn request_method(&self) -> &'static str {
        self.request_method
    }

    #[must_use]
    pub const fn request_path(&self) -> &'static str {
        self.request_path
    }

    /// The policy does not inspect a GraphQL body for read-only authority.
    #[must_use]
    pub const fn body_sensitive_authorization(&self) -> bool {
        self.body_sensitive_authorization
    }

    #[must_use]
    pub const fn response_media_types(&self) -> &'static [&'static str] {
        self.response_media_types
    }

    #[must_use]
    pub const fn max_json_depth(&self) -> usize {
        self.max_json_depth
    }

    #[must_use]
    pub const fn reject_duplicate_members(&self) -> bool {
        true
    }

    #[must_use]
    pub const fn body_bytes_preserved(&self) -> bool {
        true
    }

    #[must_use]
    pub const fn content_encoding_absent(&self) -> bool {
        true
    }

    #[must_use]
    pub const fn credential_scan_forms(&self) -> &'static [CredentialScanForm] {
        self.credential_scan
    }

    /// No claim is made that the finite encodings catch arbitrary transforms.
    #[must_use]
    pub const fn transformation_completeness_claim(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn automatic_provider_request_retries(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn live_provider_proof_required(&self) -> bool {
        true
    }

    /// Resolves a profile's response policy reference for admission.
    pub fn resolve(reference: Option<&ResponsePolicyRef>) -> Result<Self, LinearResponsePolicyError> {
        let reference = reference.ok_or(LinearResponsePolicyError::MissingPolicy)?;
        Self::PINNED.admit(reference)?;
        Self::from_registered_bytes(LINEAR_RESPONSE_POLICY_BYTES)
    }

    /// Verifies the immutable id and digest pin on a profile reference.
    pub fn admit(&self, reference: &ResponsePolicyRef) -> Result<(), LinearResponsePolicyError> {
        let policy_id = reference
            .policy_id
            .as_option()
            .map(|id| id.value.as_str())
            .ok_or(LinearResponsePolicyError::UnknownPolicyId)?;
        if policy_id != LINEAR_RESPONSE_POLICY_ID {
            return Err(LinearResponsePolicyError::UnknownPolicyId);
        }
        let digest = reference
            .policy_digest
            .as_option()
            .ok_or(LinearResponsePolicyError::InvalidPolicyDigest)?;
        if digest.algorithm != "sha256" || digest.value.len() != LINEAR_RESPONSE_POLICY_SHA256.len() {
            return Err(LinearResponsePolicyError::InvalidPolicyDigest);
        }
        if digest.value.as_slice() != LINEAR_RESPONSE_POLICY_SHA256 {
            return Err(LinearResponsePolicyError::DigestMismatch);
        }
        Ok(())
    }

    /// Verifies deployment-registered policy bytes against the pin and parses
    /// their typed constraints. The original bytes are digest-checked before
    /// parsing and are never re-serialized as the policy version.
    pub fn from_registered_bytes(bytes: &[u8]) -> Result<Self, LinearResponsePolicyError> {
        if Sha256::digest(bytes).as_slice() != LINEAR_RESPONSE_POLICY_SHA256 {
            return Err(LinearResponsePolicyError::DigestMismatch);
        }
        validate_json(bytes, LINEAR_MAX_JSON_DEPTH, &[])
            .map_err(|_| LinearResponsePolicyError::InvalidPolicyDocument)?;
        let document: PolicyDocument =
            serde_json::from_slice(bytes).map_err(|_| LinearResponsePolicyError::InvalidPolicyDocument)?;
        document.into_policy()
    }

    /// Admission and runtime registration must both succeed.
    pub fn from_registration(reference: &ResponsePolicyRef, bytes: &[u8]) -> Result<Self, LinearResponsePolicyError> {
        Self::PINNED.admit(reference)?;
        Self::from_registered_bytes(bytes)
    }

    /// Enforces the finite request method, exact path component, and media
    /// type. The caller passes the path without its query string.
    pub fn check_request(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
    ) -> Result<(), LinearResponsePolicyError> {
        if method != self.request_method {
            return Err(LinearResponsePolicyError::RequestMethod);
        }
        if path != self.request_path {
            return Err(LinearResponsePolicyError::RequestPath);
        }
        let mut content_types = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        let value = content_types
            .next()
            .map(|(_, value)| value.as_bytes())
            .ok_or(LinearResponsePolicyError::RequestMediaType)?;
        if content_types.next().is_some() {
            return Err(LinearResponsePolicyError::RequestMediaType);
        }
        let media_type = parse_media_type(value).ok_or(LinearResponsePolicyError::RequestMediaType)?;
        if !media_type.eq_ignore_ascii_case(self.request_media_type.as_bytes()) {
            return Err(LinearResponsePolicyError::RequestMediaType);
        }
        Ok(())
    }

    /// Validates a response without taking ownership of its bytes.
    pub fn check_response(
        &self,
        status: u16,
        headers: &[(String, Vec<u8>)],
        body: &[u8],
        secrets: &[&[u8]],
    ) -> Result<(), LinearResponsePolicyError> {
        let _ = status;
        let forms = CredentialForms::from_secrets(secrets);
        for (_, value) in headers {
            if forms.contains(value) {
                return Err(LinearResponsePolicyError::CredentialEcho);
            }
        }
        if headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        {
            return Err(LinearResponsePolicyError::ResponseContentEncoding);
        }
        let mut content_types = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        let value = content_types
            .next()
            .map(|(_, value)| value.as_slice())
            .ok_or(LinearResponsePolicyError::ResponseMediaType)?;
        if content_types.next().is_some() {
            return Err(LinearResponsePolicyError::ResponseMediaType);
        }
        let media_type = parse_media_type(value).ok_or(LinearResponsePolicyError::ResponseMediaType)?;
        if !self
            .response_media_types
            .iter()
            .any(|allowed| media_type.eq_ignore_ascii_case(allowed.as_bytes()))
        {
            return Err(LinearResponsePolicyError::ResponseMediaType);
        }
        validate_json(body, self.max_json_depth, forms.needles())
    }

    /// Validates and takes ownership of the exact provider bytes.
    pub fn accept_response(
        &self,
        status: u16,
        headers: Vec<(String, Vec<u8>)>,
        body: Vec<u8>,
        secrets: &[&[u8]],
    ) -> Result<PolicyCheckedResponse, LinearResponsePolicyError> {
        self.check_response(status, &headers, &body, secrets)?;
        Ok(PolicyCheckedResponse { status, headers, body })
    }

    /// Observations describe provider evidence; they never change authority.
    #[must_use]
    pub const fn observe_http_status(&self, status: u16) -> Option<LinearProviderObservation> {
        match status {
            401 => Some(LinearProviderObservation::AuthenticationObservationOnly),
            403 => Some(LinearProviderObservation::AuthorizationObservationOnly),
            429 => Some(LinearProviderObservation::RateLimited),
            _ => None,
        }
    }

    /// Only the documented RATELIMITED code is recognized.
    #[must_use]
    pub fn observe_graphql_error_code(&self, code: &str) -> LinearProviderObservation {
        if code == "RATELIMITED" {
            LinearProviderObservation::RateLimited
        } else {
            LinearProviderObservation::PreserveWithoutAuthorityInference
        }
    }

    /// Refresh invalid_grant belongs to custody reconnect, not an API retry.
    #[must_use]
    pub fn observe_refresh_error(&self, error: &str) -> Option<LinearProviderObservation> {
        (error == "invalid_grant").then_some(LinearProviderObservation::ReconnectRequired)
    }
}

/// A provider response whose bytes passed the pinned policy unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyCheckedResponse {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

impl PolicyCheckedResponse {
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    #[must_use]
    pub fn headers(&self) -> &[(String, Vec<u8>)] {
        &self.headers
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    #[must_use]
    pub fn into_parts(self) -> (u16, ResponseHeaderFields, Vec<u8>) {
        (self.status, self.headers, self.body)
    }
}

struct CredentialForms {
    needles: Vec<Zeroizing<Vec<u8>>>,
}

impl CredentialForms {
    fn from_secrets(secrets: &[&[u8]]) -> Self {
        let mut needles = Vec::new();
        for secret in secrets {
            if secret.is_empty() {
                continue;
            }
            push_unique(&mut needles, Zeroizing::new(secret.to_vec()));
            push_unique(
                &mut needles,
                Zeroizing::new(BASE64_STANDARD.encode(secret).into_bytes()),
            );
            push_unique(
                &mut needles,
                Zeroizing::new(BASE64_URL_SAFE_NO_PAD.encode(secret).into_bytes()),
            );
            push_unique(&mut needles, percent_encoded(secret, true));
            push_unique(&mut needles, percent_encoded(secret, false));
        }
        Self { needles }
    }

    fn needles(&self) -> &[Zeroizing<Vec<u8>>] {
        &self.needles
    }

    fn contains(&self, haystack: &[u8]) -> bool {
        self.needles.iter().any(|needle| contains_bytes(haystack, needle))
    }
}

fn push_unique(values: &mut Vec<Zeroizing<Vec<u8>>>, value: Zeroizing<Vec<u8>>) {
    if !value.is_empty() && !values.iter().any(|existing| existing.as_slice() == value.as_slice()) {
        values.push(value);
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|window| window == needle)
}

fn percent_encoded(secret: &[u8], uppercase: bool) -> Zeroizing<Vec<u8>> {
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    const LOWER: &[u8; 16] = b"0123456789abcdef";
    let hex = if uppercase { UPPER } else { LOWER };
    let mut encoded = Zeroizing::new(Vec::with_capacity(secret.len().saturating_mul(3)));
    for byte in secret {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(*byte);
        } else {
            encoded.push(b'%');
            encoded.push(hex[usize::from(byte >> 4)]);
            encoded.push(hex[usize::from(byte & 0x0f)]);
        }
    }
    encoded
}

fn parse_media_type(value: &[u8]) -> Option<&[u8]> {
    let mut segments = value.split(|byte| *byte == b';');
    let essence = trim_ows(segments.next()?);
    if !is_media_type(essence) {
        return None;
    }
    for parameter in segments {
        if !is_media_type_parameter(trim_ows(parameter)) {
            return None;
        }
    }
    Some(essence)
}

fn trim_ows(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(|byte| matches!(byte, b' ' | b'\t')) {
        value = &value[1..];
    }
    while value.last().is_some_and(|byte| matches!(byte, b' ' | b'\t')) {
        value = &value[..value.len() - 1];
    }
    value
}

fn is_media_type(value: &[u8]) -> bool {
    let mut parts = value.split(|byte| *byte == b'/');
    let Some(kind) = parts.next() else {
        return false;
    };
    let Some(subtype) = parts.next() else {
        return false;
    };
    !kind.is_empty()
        && !subtype.is_empty()
        && parts.next().is_none()
        && kind.iter().all(|byte| is_token(*byte))
        && subtype.iter().all(|byte| is_token(*byte))
}

fn is_media_type_parameter(parameter: &[u8]) -> bool {
    let Some(equals) = parameter.iter().position(|byte| *byte == b'=') else {
        return false;
    };
    let name = &parameter[..equals];
    let value = &parameter[equals + 1..];
    !name.is_empty() && name.iter().all(|byte| is_token(*byte)) && is_parameter_value(value)
}

fn is_parameter_value(value: &[u8]) -> bool {
    if value.is_empty() {
        return false;
    }
    if value[0] == b'"' {
        if value.len() < 2 || value[value.len() - 1] != b'"' {
            return false;
        }
        let mut offset = 1;
        while offset < value.len() - 1 {
            let byte = value[offset];
            if byte == b'\\' {
                offset += 1;
                let escaped = *value.get(offset).unwrap_or(&0);
                if offset >= value.len() - 1 || !is_quoted_pair(escaped) {
                    return false;
                }
            } else if !is_qdtext(byte) {
                return false;
            }
            offset += 1;
        }
        return true;
    }
    value.iter().all(|byte| is_token(*byte))
}

const fn is_qdtext(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ' | b'!' | b'#'..=b'[' | b']'..=b'~' | 0x80..=0xff)
}

const fn is_quoted_pair(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ' | b'!'..=b'~' | 0x80..=0xff)
}

const fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
        )
}

fn validate_json(
    bytes: &[u8],
    max_depth: usize,
    needles: &[Zeroizing<Vec<u8>>],
) -> Result<(), LinearResponsePolicyError> {
    let state = JsonWalkState {
        needles,
        credential_found: Cell::new(false),
        violation: Cell::new(None),
    };
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let seed = JsonDocumentSeed {
        state: &state,
        max_depth,
    };
    if seed.deserialize(&mut deserializer).is_err() {
        return Err(match state.violation.get() {
            Some(JsonViolation::DuplicateMember) => LinearResponsePolicyError::DuplicateMember,
            Some(JsonViolation::DepthExceeded) => LinearResponsePolicyError::DepthExceeded,
            Some(JsonViolation::RootNotObject) => LinearResponsePolicyError::RootNotObject,
            None => LinearResponsePolicyError::InvalidJson,
        });
    }
    if deserializer.end().is_err() {
        return Err(LinearResponsePolicyError::InvalidJson);
    }
    if state.credential_found.get() {
        return Err(LinearResponsePolicyError::CredentialEcho);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum JsonViolation {
    DuplicateMember,
    DepthExceeded,
    RootNotObject,
}

struct JsonWalkState<'a> {
    needles: &'a [Zeroizing<Vec<u8>>],
    credential_found: Cell<bool>,
    violation: Cell<Option<JsonViolation>>,
}

struct JsonDocumentSeed<'a, 'state> {
    state: &'state JsonWalkState<'a>,
    max_depth: usize,
}

impl<'de, 'a, 'state> DeserializeSeed<'de> for JsonDocumentSeed<'a, 'state> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(JsonWalker {
            state: self.state,
            depth: 0,
            max_depth: self.max_depth,
            root: true,
        })
    }
}

struct JsonWalker<'a, 'state> {
    state: &'state JsonWalkState<'a>,
    depth: usize,
    max_depth: usize,
    root: bool,
}

impl<'a, 'state> JsonWalker<'a, 'state> {
    fn violation<E>(&self, violation: JsonViolation) -> E
    where
        E: de::Error,
    {
        if self.state.violation.get().is_none() {
            self.state.violation.set(Some(violation));
        }
        E::custom("linear response policy JSON violation")
    }

    fn enter_container<E>(&self) -> Result<usize, E>
    where
        E: de::Error,
    {
        let depth = self.depth.saturating_add(1);
        if depth > self.max_depth {
            return Err(self.violation(JsonViolation::DepthExceeded));
        }
        Ok(depth)
    }

    fn scan(&self, value: &[u8]) {
        if self.state.needles.iter().any(|needle| contains_bytes(value, needle)) {
            self.state.credential_found.set(true);
        }
    }
}

impl<'de, 'a, 'state> Visitor<'de> for JsonWalker<'a, 'state> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("one bounded JSON object")
    }

    fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        Ok(())
    }

    fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        Ok(())
    }

    fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        Ok(())
    }

    fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        Ok(())
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        self.scan(value.as_bytes());
        Ok(())
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        self.scan(value.as_bytes());
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        Ok(())
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        Ok(())
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        if self.root {
            return Err(self.violation(JsonViolation::RootNotObject));
        }
        let depth = self.enter_container()?;
        while sequence
            .next_element_seed(JsonWalkerSeed {
                state: self.state,
                depth,
                max_depth: self.max_depth,
            })?
            .is_some()
        {}
        Ok(())
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let depth = self.enter_container()?;
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(self.violation(JsonViolation::DuplicateMember));
            }
            self.scan(key.as_bytes());
            map.next_value_seed(JsonWalkerSeed {
                state: self.state,
                depth,
                max_depth: self.max_depth,
            })?;
        }
        Ok(())
    }
}

struct JsonWalkerSeed<'a, 'state> {
    state: &'state JsonWalkState<'a>,
    depth: usize,
    max_depth: usize,
}

impl<'de, 'a, 'state> DeserializeSeed<'de> for JsonWalkerSeed<'a, 'state> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(JsonWalker {
            state: self.state,
            depth: self.depth,
            max_depth: self.max_depth,
            root: false,
        })
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyDocument {
    policy_id: String,
    version: u32,
    request: RequestPolicyDocument,
    response: ResponsePolicyDocument,
    observations: ObservationsDocument,
    admission: AdmissionDocument,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestPolicyDocument {
    media_type: String,
    methods: Vec<String>,
    path: String,
    body_sensitive_authorization: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponsePolicyDocument {
    media_types: Vec<String>,
    root: String,
    max_json_depth: usize,
    reject_duplicate_members: bool,
    body_bytes_preserved: bool,
    content_encoding: String,
    credential_scan: Vec<String>,
    transformation_completeness_claim: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservationsDocument {
    http_401: String,
    http_403: String,
    http_429: String,
    #[serde(rename = "graphql_error_code_RATELIMITED")]
    graphql_error_code_ratelimited: String,
    unknown_graphql_error: String,
    refresh_invalid_grant: String,
    automatic_provider_request_retries: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmissionDocument {
    requires_registered_runtime_policy_digest: bool,
    missing_policy: String,
    digest_mismatch: String,
    live_provider_proof_required: bool,
}

impl PolicyDocument {
    fn into_policy(self) -> Result<LinearResponsePolicy, LinearResponsePolicyError> {
        if self.policy_id != LINEAR_RESPONSE_POLICY_ID {
            return Err(LinearResponsePolicyError::UnknownPolicyId);
        }
        if self.version != LINEAR_RESPONSE_POLICY_VERSION {
            return Err(LinearResponsePolicyError::UnsupportedPolicyVersion);
        }
        let request_ok = self.request.media_type == LINEAR_REQUEST_MEDIA_TYPE
            && self.request.methods.len() == 1
            && self.request.methods[0] == LINEAR_REQUEST_METHOD
            && self.request.path == LINEAR_REQUEST_PATH
            && !self.request.body_sensitive_authorization;
        let response_ok = self.response.media_types.len() == LINEAR_RESPONSE_MEDIA_TYPES.len()
            && self
                .response
                .media_types
                .iter()
                .map(String::as_str)
                .eq(LINEAR_RESPONSE_MEDIA_TYPES.iter().copied())
            && self.response.root == "object"
            && self.response.max_json_depth == LINEAR_MAX_JSON_DEPTH
            && self.response.reject_duplicate_members
            && self.response.body_bytes_preserved
            && self.response.content_encoding == "absent"
            && self
                .response
                .credential_scan
                .iter()
                .map(String::as_str)
                .eq(CredentialScanForm::ALL.iter().map(|form| form.as_str()))
            && !self.response.transformation_completeness_claim;
        let observations_ok = self.observations.http_401 == "AUTHENTICATION_OBSERVATION_ONLY"
            && self.observations.http_403 == "AUTHORIZATION_OBSERVATION_ONLY"
            && self.observations.http_429 == "RATE_LIMITED"
            && self.observations.graphql_error_code_ratelimited == "RATE_LIMITED"
            && self.observations.unknown_graphql_error == "PRESERVE_WITHOUT_AUTHORITY_INFERENCE"
            && self.observations.refresh_invalid_grant == "RECONNECT_REQUIRED"
            && !self.observations.automatic_provider_request_retries;
        let admission_ok = self.admission.requires_registered_runtime_policy_digest
            && self.admission.missing_policy == "REFUSE"
            && self.admission.digest_mismatch == "REFUSE"
            && self.admission.live_provider_proof_required;
        if !(request_ok && response_ok && observations_ok && admission_ok) {
            return Err(LinearResponsePolicyError::InvalidPolicyDocument);
        }
        Ok(LinearResponsePolicy::PINNED)
    }
}

#[cfg(test)]
mod tests;
