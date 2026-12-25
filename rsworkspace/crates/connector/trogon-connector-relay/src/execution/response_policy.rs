//! Digest-pinned JSON response policies for bounded GraphQL requests.
//!
//! Both a reviewed registry entry and matching deployment bytes are required.
//! All providers share the same credential, parsing and retry safeguards.

mod registry;

// Preserve the original public names for existing relay clients.
pub use ProviderObservation as LinearProviderObservation;
pub use ResponsePolicy as LinearResponsePolicy;
pub use ResponsePolicyError as LinearResponsePolicyError;

use std::cell::Cell;
use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD as BASE64_URL_SAFE_NO_PAD};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use trogonai_proto::connections::catalog::v1alpha1::ResponsePolicyRef;
use trogonai_proto::connections::types::v1alpha1::ProxyBinding;
use zeroize::Zeroizing;

/// Returns whether a binding targets a provider that has a reviewed response policy.
pub(super) fn requires_response_policy(binding: &ProxyBinding) -> bool {
    binding.upstream.as_option().is_some_and(|upstream| {
        upstream
            .host
            .trim_end_matches('.')
            .eq_ignore_ascii_case("api.linear.app")
    })
}

/// A binding must carry exactly the policy selected by its pinned profile.
/// A destination with a mandatory policy cannot use the generic HTTP path.
pub(super) fn validate_binding_policy(
    binding: &ProxyBinding,
    reference: Option<&ResponsePolicyRef>,
    policy: Option<&ResponsePolicy>,
) -> Result<(), ResponsePolicyError> {
    match (reference, policy) {
        (Some(reference), Some(policy)) => policy.admit(reference)?,
        (None, None) => {}
        _ => return Err(ResponsePolicyError::MissingPolicy),
    }
    let upstream = binding.upstream.as_option().ok_or(ResponsePolicyError::MissingPolicy)?;
    registry::reviewed()?.validate_host(&upstream.host, policy)
}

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
pub enum ProviderObservation {
    AuthenticationObservationOnly,
    AuthorizationObservationOnly,
    RateLimited,
    PreserveWithoutAuthorityInference,
    ReconnectRequired,
}

impl ProviderObservation {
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
pub enum ResponsePolicyError {
    #[error("the connector profile does not register a response policy")]
    MissingPolicy,
    #[error("the response policy id is not supported by this runtime")]
    UnknownPolicyId,
    #[error("the response policy digest is malformed")]
    InvalidPolicyDigest,
    #[error("the response policy digest does not match the pinned response policy")]
    DigestMismatch,
    #[error("the registered response policy is not valid strict bounded JSON")]
    InvalidPolicyDocument,
    #[error("the registered response policy version is not supported")]
    UnsupportedPolicyVersion,
    #[error("the request method is not permitted by the pinned response policy")]
    RequestMethod,
    #[error("the request path is not permitted by the pinned response policy")]
    RequestPath,
    #[error("the request media type is not permitted by the pinned response policy")]
    RequestMediaType,
    #[error("the response media type is not permitted by the pinned response policy")]
    ResponseMediaType,
    #[error("the response content coding is not permitted by the pinned response policy")]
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

impl ResponsePolicyError {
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

/// An immutable policy whose constraints come from the reviewed registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResponsePolicy {
    policy_id: &'static str,
    digest: [u8; 32],
    request_media_type: &'static str,
    request_method: &'static str,
    request_path: &'static str,
    body_sensitive_authorization: bool,
    response_media_types: &'static [&'static str],
    max_json_depth: usize,
    credential_scan: &'static [CredentialScanForm],
}

impl ResponsePolicy {
    const PINNED: Self = Self {
        policy_id: LINEAR_RESPONSE_POLICY_ID,
        digest: LINEAR_RESPONSE_POLICY_SHA256,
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
        self.policy_id
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        registry::VERSION
    }

    #[must_use]
    pub const fn digest_sha256(&self) -> [u8; 32] {
        self.digest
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

    /// Compatibility constructor for the bundled Linear document. Other policies
    /// need explicit deployment bytes through `from_registration`.
    pub fn resolve(reference: Option<&ResponsePolicyRef>) -> Result<Self, ResponsePolicyError> {
        let reference = reference.ok_or(ResponsePolicyError::MissingPolicy)?;
        Self::PINNED.admit(reference)?;
        Self::from_registered_bytes(LINEAR_RESPONSE_POLICY_BYTES)
    }

    /// Verifies the immutable id and digest pin on a profile reference.
    pub fn admit(&self, reference: &ResponsePolicyRef) -> Result<(), ResponsePolicyError> {
        let policy_id = reference
            .policy_id
            .as_option()
            .map(|id| id.value.as_str())
            .ok_or(ResponsePolicyError::UnknownPolicyId)?;
        if policy_id != self.policy_id {
            return Err(ResponsePolicyError::UnknownPolicyId);
        }
        let digest = reference
            .policy_digest
            .as_option()
            .ok_or(ResponsePolicyError::InvalidPolicyDigest)?;
        if digest.algorithm != "sha256" || digest.value.len() != self.digest.len() {
            return Err(ResponsePolicyError::InvalidPolicyDigest);
        }
        if digest.value.as_slice() != self.digest {
            return Err(ResponsePolicyError::DigestMismatch);
        }
        Ok(())
    }

    /// Verifies deployment-registered policy bytes against the pin and parses
    /// their typed constraints. The original bytes are digest-checked before
    /// parsing and are never re-serialized as the policy version.
    pub fn from_registered_bytes(bytes: &[u8]) -> Result<Self, ResponsePolicyError> {
        registry::reviewed()?.registered(None, bytes)
    }

    /// Admission and runtime registration must both succeed.
    pub fn from_registration(reference: &ResponsePolicyRef, bytes: &[u8]) -> Result<Self, ResponsePolicyError> {
        registry::reviewed()?.registered(Some(reference), bytes)
    }

    fn validate_document(self, bytes: &[u8]) -> Result<Self, ResponsePolicyError> {
        validate_json(bytes, registry::MAX_JSON_DEPTH, &[]).map_err(|_| ResponsePolicyError::InvalidPolicyDocument)?;
        let document: PolicyDocument =
            serde_json::from_slice(bytes).map_err(|_| ResponsePolicyError::InvalidPolicyDocument)?;
        document.validate(&self)?;
        Ok(self)
    }

    /// Enforces the finite request method, exact path component, and media
    /// type. The caller passes the path without its query string.
    pub fn check_request(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
    ) -> Result<(), ResponsePolicyError> {
        if method != self.request_method {
            return Err(ResponsePolicyError::RequestMethod);
        }
        if path != self.request_path {
            return Err(ResponsePolicyError::RequestPath);
        }
        let mut content_types = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        let value = content_types
            .next()
            .map(|(_, value)| value.as_bytes())
            .ok_or(ResponsePolicyError::RequestMediaType)?;
        if content_types.next().is_some() {
            return Err(ResponsePolicyError::RequestMediaType);
        }
        let media_type = parse_media_type(value).ok_or(ResponsePolicyError::RequestMediaType)?;
        if !media_type.eq_ignore_ascii_case(self.request_media_type.as_bytes()) {
            return Err(ResponsePolicyError::RequestMediaType);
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
    ) -> Result<(), ResponsePolicyError> {
        let _ = status;
        let forms = CredentialForms::from_secrets(secrets);
        for (_, value) in headers {
            if forms.contains(value) {
                return Err(ResponsePolicyError::CredentialEcho);
            }
        }
        if headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        {
            return Err(ResponsePolicyError::ResponseContentEncoding);
        }
        let mut content_types = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"));
        let value = content_types
            .next()
            .map(|(_, value)| value.as_slice())
            .ok_or(ResponsePolicyError::ResponseMediaType)?;
        if content_types.next().is_some() {
            return Err(ResponsePolicyError::ResponseMediaType);
        }
        let media_type = parse_media_type(value).ok_or(ResponsePolicyError::ResponseMediaType)?;
        if !self
            .response_media_types
            .iter()
            .any(|allowed| media_type.eq_ignore_ascii_case(allowed.as_bytes()))
        {
            return Err(ResponsePolicyError::ResponseMediaType);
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
    ) -> Result<PolicyCheckedResponse, ResponsePolicyError> {
        self.check_response(status, &headers, &body, secrets)?;
        Ok(PolicyCheckedResponse { status, headers, body })
    }

    /// Observations describe provider evidence; they never change authority.
    #[must_use]
    pub const fn observe_http_status(&self, status: u16) -> Option<ProviderObservation> {
        match status {
            401 => Some(ProviderObservation::AuthenticationObservationOnly),
            403 => Some(ProviderObservation::AuthorizationObservationOnly),
            429 => Some(ProviderObservation::RateLimited),
            _ => None,
        }
    }

    /// Only the documented RATELIMITED code is recognized.
    #[must_use]
    pub fn observe_graphql_error_code(&self, code: &str) -> ProviderObservation {
        if code == "RATELIMITED" {
            ProviderObservation::RateLimited
        } else {
            ProviderObservation::PreserveWithoutAuthorityInference
        }
    }

    /// Refresh invalid_grant belongs to custody reconnect, not an API retry.
    #[must_use]
    pub fn observe_refresh_error(&self, error: &str) -> Option<ProviderObservation> {
        (error == "invalid_grant").then_some(ProviderObservation::ReconnectRequired)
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

fn validate_json(bytes: &[u8], max_depth: usize, needles: &[Zeroizing<Vec<u8>>]) -> Result<(), ResponsePolicyError> {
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
            Some(JsonViolation::DuplicateMember) => ResponsePolicyError::DuplicateMember,
            Some(JsonViolation::DepthExceeded) => ResponsePolicyError::DepthExceeded,
            Some(JsonViolation::RootNotObject) => ResponsePolicyError::RootNotObject,
            None => ResponsePolicyError::InvalidJson,
        });
    }
    if deserializer.end().is_err() {
        return Err(ResponsePolicyError::InvalidJson);
    }
    if state.credential_found.get() {
        return Err(ResponsePolicyError::CredentialEcho);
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
        E::custom("response policy JSON violation")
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
    fn validate(&self, policy: &ResponsePolicy) -> Result<(), ResponsePolicyError> {
        if self.policy_id != policy.policy_id {
            return Err(ResponsePolicyError::UnknownPolicyId);
        }
        if self.version != registry::VERSION {
            return Err(ResponsePolicyError::UnsupportedPolicyVersion);
        }
        let request_ok = self.request.media_type == policy.request_media_type
            && self.request.methods.len() == 1
            && self.request.methods[0] == policy.request_method
            && self.request.path == policy.request_path
            && !self.request.body_sensitive_authorization;
        let response_ok = self.response.media_types.len() == policy.response_media_types.len()
            && self
                .response
                .media_types
                .iter()
                .map(String::as_str)
                .eq(policy.response_media_types.iter().copied())
            && self.response.root == "object"
            && self.response.max_json_depth == policy.max_json_depth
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
            return Err(ResponsePolicyError::InvalidPolicyDocument);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

mod constants;
pub use constants::LINEAR_MAX_JSON_DEPTH;
pub use constants::LINEAR_REQUEST_MEDIA_TYPE;
pub use constants::LINEAR_REQUEST_METHOD;
pub use constants::LINEAR_REQUEST_PATH;
pub use constants::LINEAR_RESPONSE_MEDIA_TYPES;
pub use constants::LINEAR_RESPONSE_POLICY_BYTES;
pub use constants::LINEAR_RESPONSE_POLICY_ID;
pub use constants::LINEAR_RESPONSE_POLICY_SHA256;
pub use constants::LINEAR_RESPONSE_POLICY_SHA256_BASE64;
pub use constants::LINEAR_RESPONSE_POLICY_VERSION;
