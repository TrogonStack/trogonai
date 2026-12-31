//! Typed OAuth token-endpoint requests and responses.
//!
//! Requests are form-encoded from dispatch-owned protocol fields plus the
//! release's reviewed fixed parameters. Responses are parsed against the
//! RFC 6749 top-level fields unless the pinned release supplies an exact
//! JSON-pointer mapping; there is no heuristic probing or coercion.

use std::collections::HashSet;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa_types::google::protobuf::Timestamp;
use serde::Deserializer;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use trogon_std::SecretString;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{AccessExpiry, access_expiry::Evidence};
use trogonai_connections_proto::catalog::v1alpha1::{
    LifetimeEncoding as ProtoLifetimeEncoding, OAuthProfile, OAuthResponseMapping as ProtoOAuthResponseMapping,
    ScopeEncoding as ProtoScopeEncoding, ScopeNormalization as ProtoScopeNormalization,
    ScopeSeparator as ProtoScopeSeparator, o_auth_bearer_type_source, omitted_access_expiry,
};
use trogonai_secrets_credentials_proto::v1alpha1::TokenEndpointError;

use super::{
    ProviderGrantError, ProviderRefusal, ProviderTokens, ProviderUncertainty, UncertaintyReason,
    egress::{ProviderHttp, ProviderHttpError, ProviderHttpRequest},
};

#[derive(Debug, thiserror::Error)]
pub enum RequestBuildError {
    #[error("duplicate token request parameter: {0}")]
    DuplicateParameter(String),
    #[error("invalid reviewed fixed parameter: {0}")]
    InvalidFixedParameter(String),
    #[error("invalid scope value")]
    InvalidScope,
    #[error("invalid response mapping")]
    InvalidMapping,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeSeparator {
    Space,
    Comma,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeNormalization {
    Exact,
    AsciiCaseInsensitive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifetimeEncoding {
    JsonInteger,
    DecimalString,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeEncoding {
    DelimitedString,
    StringArray,
    SpaceDelimitedString,
    CommaDelimitedString,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BearerTypeSource {
    ResponseField(String),
    DocumentedBearer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifetimeField {
    pub pointer: String,
    pub encoding: LifetimeEncoding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeField {
    pub pointer: String,
    pub encoding: ScopeEncoding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OAuthResponseMapping {
    pub access_pointer: String,
    pub bearer_type: BearerTypeSource,
    pub refresh_pointer: Option<String>,
    pub access_lifetime: Option<LifetimeField>,
    pub refresh_lifetime: Option<LifetimeField>,
    pub scopes: Option<ScopeField>,
}

impl TryFrom<&ProtoOAuthResponseMapping> for OAuthResponseMapping {
    type Error = RequestBuildError;

    fn try_from(value: &ProtoOAuthResponseMapping) -> Result<Self, Self::Error> {
        let access_pointer = value
            .access_field
            .as_option()
            .map(|field| field.pointer.clone())
            .ok_or(RequestBuildError::InvalidMapping)?;
        let bearer_type = match value.bearer_type.as_option().and_then(|source| source.source.as_ref()) {
            Some(o_auth_bearer_type_source::Source::ResponseField(field)) => {
                BearerTypeSource::ResponseField(field.pointer.clone())
            }
            Some(o_auth_bearer_type_source::Source::DocumentedBearer(_)) => BearerTypeSource::DocumentedBearer,
            None => return Err(RequestBuildError::InvalidMapping),
        };
        let lifetime = |field: &buffa::MessageField<
            trogonai_connections_proto::catalog::v1alpha1::OAuthLifetimeField,
            buffa::Inline<trogonai_connections_proto::catalog::v1alpha1::OAuthLifetimeField>,
        >| {
            field.as_option().map(|field| {
                let encoding = match field.encoding.to_i32() {
                    value if value == ProtoLifetimeEncoding::JsonInteger as i32 => LifetimeEncoding::JsonInteger,
                    value if value == ProtoLifetimeEncoding::DecimalString as i32 => LifetimeEncoding::DecimalString,
                    _ => return Err(RequestBuildError::InvalidMapping),
                };
                Ok(LifetimeField {
                    pointer: field
                        .field
                        .as_option()
                        .map(|field| field.pointer.clone())
                        .ok_or(RequestBuildError::InvalidMapping)?,
                    encoding,
                })
            })
        };
        let access_lifetime = lifetime(&value.access_lifetime).transpose()?;
        let refresh_lifetime = lifetime(&value.refresh_lifetime).transpose()?;
        let scopes = value
            .scopes
            .as_option()
            .map(|scope| {
                let encoding = match scope.encoding.to_i32() {
                    value if value == ProtoScopeEncoding::DelimitedString as i32 => ScopeEncoding::DelimitedString,
                    value if value == ProtoScopeEncoding::StringArray as i32 => ScopeEncoding::StringArray,
                    value if value == ProtoScopeEncoding::SpaceDelimitedString as i32 => {
                        ScopeEncoding::SpaceDelimitedString
                    }
                    value if value == ProtoScopeEncoding::CommaDelimitedString as i32 => {
                        ScopeEncoding::CommaDelimitedString
                    }
                    _ => return Err(RequestBuildError::InvalidMapping),
                };
                Ok(ScopeField {
                    pointer: scope
                        .field
                        .as_option()
                        .map(|field| field.pointer.clone())
                        .ok_or(RequestBuildError::InvalidMapping)?,
                    encoding,
                })
            })
            .transpose()?;
        let mapping = Self {
            access_pointer,
            bearer_type,
            refresh_pointer: value.refresh_field.as_option().map(|field| field.pointer.clone()),
            access_lifetime,
            refresh_lifetime,
            scopes,
        };
        mapping.validate()?;
        Ok(mapping)
    }
}

impl OAuthResponseMapping {
    fn validate(&self) -> Result<(), RequestBuildError> {
        let mut pointers = vec![self.access_pointer.as_str()];
        if let BearerTypeSource::ResponseField(pointer) = &self.bearer_type {
            pointers.push(pointer);
        }
        pointers.extend(self.refresh_pointer.as_deref());
        pointers.extend(self.access_lifetime.as_ref().map(|field| field.pointer.as_str()));
        pointers.extend(self.refresh_lifetime.as_ref().map(|field| field.pointer.as_str()));
        pointers.extend(self.scopes.as_ref().map(|field| field.pointer.as_str()));
        let unique: HashSet<&str> = pointers.iter().copied().collect();
        if unique.len() != pointers.len() || pointers.iter().any(|pointer| !valid_pointer(pointer)) {
            return Err(RequestBuildError::InvalidMapping);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessExpiryPolicy {
    Reject,
    Documented(Duration),
    Unknown,
    NonExpiring,
}

impl AccessExpiryPolicy {
    /// # Errors
    ///
    /// [`RequestBuildError`] when the proto policy is unset or malformed.
    pub fn from_proto(
        value: Option<&trogonai_connections_proto::catalog::v1alpha1::OmittedAccessExpiry>,
    ) -> Result<Self, RequestBuildError> {
        let Some(policy) = value.and_then(|value| value.policy.as_ref()) else {
            return Ok(Self::Unknown);
        };
        match policy {
            omitted_access_expiry::Policy::Reject(_) => Ok(Self::Reject),
            omitted_access_expiry::Policy::Unknown(_) => Ok(Self::Unknown),
            omitted_access_expiry::Policy::NonExpiring(_) => Ok(Self::NonExpiring),
            omitted_access_expiry::Policy::DocumentedLifetime(duration) => {
                let seconds = u64::try_from(duration.seconds).map_err(|_| RequestBuildError::InvalidMapping)?;
                let nanos = u32::try_from(duration.nanos).map_err(|_| RequestBuildError::InvalidMapping)?;
                if duration.seconds < 0 || duration.nanos < 0 || nanos >= 1_000_000_000 {
                    return Err(RequestBuildError::InvalidMapping);
                }
                Ok(Self::Documented(
                    Duration::from_secs(seconds)
                        .checked_add(Duration::from_nanos(u64::from(nanos)))
                        .ok_or(RequestBuildError::InvalidMapping)?,
                ))
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct OAuthResponseSpec {
    /// Read the normalized Unix timestamp returned by the ChatGPT adapter.
    pub read_earliest_refresh_at: bool,
    pub mapping: Option<OAuthResponseMapping>,
    pub omitted_access_expiry: AccessExpiryPolicy,
    pub scope_normalization: ScopeNormalization,
    pub scope_separator: ScopeSeparator,
}

impl OAuthResponseSpec {
    #[must_use]
    pub fn rfc6749(scope_normalization: ScopeNormalization, scope_separator: ScopeSeparator) -> Self {
        Self {
            mapping: None,
            read_earliest_refresh_at: false,
            omitted_access_expiry: AccessExpiryPolicy::Unknown,
            scope_normalization,
            scope_separator,
        }
    }

    /// Builds the response/request policy from the pinned release profile.
    ///
    /// # Errors
    ///
    /// [`RequestBuildError`] when the profile carries an unknown enum or a
    /// malformed response mapping.
    pub fn from_profile(profile: &OAuthProfile) -> Result<Self, RequestBuildError> {
        let mapping = profile
            .response_mapping
            .as_option()
            .map(OAuthResponseMapping::try_from)
            .transpose()?;
        let omitted_access_expiry = AccessExpiryPolicy::from_proto(profile.omitted_access_expiry.as_option())?;
        let scope_normalization = match profile.scope_normalization.to_i32() {
            value if value == ProtoScopeNormalization::Exact as i32 => ScopeNormalization::Exact,
            value if value == ProtoScopeNormalization::AsciiCaseInsensitive as i32 => {
                ScopeNormalization::AsciiCaseInsensitive
            }
            _ => return Err(RequestBuildError::InvalidMapping),
        };
        let scope_separator = match profile.scope_separator.to_i32() {
            value if value == ProtoScopeSeparator::Space as i32 => ScopeSeparator::Space,
            value if value == ProtoScopeSeparator::Comma as i32 => ScopeSeparator::Comma,
            _ => return Err(RequestBuildError::InvalidMapping),
        };
        Ok(Self {
            mapping,
            read_earliest_refresh_at: false,
            omitted_access_expiry,
            scope_normalization,
            scope_separator,
        })
    }
}

pub(crate) struct TokenRequestBuilder {
    pairs: Vec<(String, String)>,
    keys: HashSet<String>,
}

impl TokenRequestBuilder {
    pub(crate) fn new() -> Self {
        Self {
            pairs: Vec::new(),
            keys: HashSet::new(),
        }
    }

    pub(crate) fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) -> Result<(), RequestBuildError> {
        let key = key.into();
        if !self.keys.insert(key.clone()) {
            return Err(RequestBuildError::DuplicateParameter(key));
        }
        self.pairs.push((key, value.into()));
        Ok(())
    }

    pub(crate) fn fixed(&mut self, fixed: &[(String, String)]) -> Result<(), RequestBuildError> {
        for (key, value) in fixed {
            if !valid_fixed_key(key) {
                return Err(RequestBuildError::InvalidFixedParameter(key.clone()));
            }
            self.insert(key.clone(), value.clone())?;
        }
        Ok(())
    }

    /// Fixed parameters on a `GrantAccessTarget` additionally cannot supply
    /// dispatch-owned audience or exchange identity fields.
    pub(crate) fn fixed_target(&mut self, fixed: &[(String, String)]) -> Result<(), RequestBuildError> {
        const TARGET_RESERVED: [&str; 6] = [
            "audience",
            "subject_token",
            "subject_token_type",
            "actor_token",
            "actor_token_type",
            "requested_token_type",
        ];
        for (key, _) in fixed {
            if TARGET_RESERVED.contains(&key.as_str()) {
                return Err(RequestBuildError::InvalidFixedParameter(key.clone()));
            }
        }
        self.fixed(fixed)
    }

    pub(crate) fn scope(&mut self, scopes: &[String], separator: ScopeSeparator) -> Result<(), RequestBuildError> {
        if scopes.is_empty() {
            return Ok(());
        }
        if scopes.iter().any(|scope| !valid_scope_token(scope)) {
            return Err(RequestBuildError::InvalidScope);
        }
        let delimiter = match separator {
            ScopeSeparator::Space => " ",
            ScopeSeparator::Comma => ",",
        };
        self.insert("scope", scopes.join(delimiter))
    }

    /// RFC 8707 and RFC 8693 allow repeated `resource` and `audience`
    /// parameters. They are dispatch-owned, so they bypass the duplicate
    /// check that protects single-valued protocol fields.
    pub(crate) fn insert_repeated(&mut self, key: &'static str, value: String) {
        debug_assert!(key == "resource" || key == "audience");
        self.pairs.push((key.to_owned(), value));
    }

    pub(crate) fn client_authentication(
        &mut self,
        authentication: &super::ClientAuthentication,
    ) -> Result<(), RequestBuildError> {
        match authentication {
            super::ClientAuthentication::None { client_id } => {
                if let Some(client_id) = client_id {
                    self.insert("client_id", client_id.clone())?;
                }
                Ok(())
            }
            super::ClientAuthentication::ClientSecretBasic { .. } => Ok(()),
            super::ClientAuthentication::ClientSecretPost {
                client_id,
                client_secret,
            } => {
                self.insert("client_id", client_id.clone())?;
                self.insert("client_secret", client_secret.as_str().to_owned())?;
                Ok(())
            }
            super::ClientAuthentication::PrivateKeyJwt { client_id, assertion } => {
                self.insert("client_id", client_id.clone())?;
                self.insert("client_assertion_type", JWT_BEARER_ASSERTION_TYPE)?;
                self.insert("client_assertion", assertion.as_str().to_owned())?;
                Ok(())
            }
        }
    }

    pub(crate) fn finish(self) -> Vec<(String, String)> {
        self.pairs
    }
}

fn valid_fixed_key(key: &str) -> bool {
    const RESERVED: [&str; 27] = [
        "access_token",
        "assertion",
        "authorization_details",
        "client_assertion",
        "client_assertion_type",
        "client_id",
        "client_secret",
        "code",
        "code_challenge",
        "code_challenge_method",
        "code_verifier",
        "grant_type",
        "id_token_hint",
        "login_hint",
        "nonce",
        "password",
        "redirect_uri",
        "refresh_token",
        "request",
        "request_uri",
        "resource",
        "response_mode",
        "response_type",
        "scope",
        "state",
        "token",
        "username",
    ];
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && key.len() <= 64
        && !RESERVED.contains(&key)
}

fn valid_scope_token(scope: &str) -> bool {
    !scope.is_empty()
        && !scope
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
}

fn valid_pointer(pointer: &str) -> bool {
    if pointer.is_empty() || !pointer.starts_with('/') {
        return false;
    }
    pointer.split('/').skip(1).all(|token| {
        let mut chars = token.chars();
        while let Some(character) = chars.next() {
            if character == '~' && !matches!(chars.next(), Some('0' | '1')) {
                return false;
            }
        }
        true
    })
}

#[derive(Debug)]
pub(crate) enum ResponseFailure {
    Malformed,
}

pub(crate) fn parse_token_success(
    spec: &OAuthResponseSpec,
    body: &[u8],
    now: SystemTime,
    expected_issued_token_type: Option<&str>,
) -> Result<ProviderTokens, ResponseFailure> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(ResponseFailure::Malformed);
    }
    let document = parse_json(body)?;
    let default_bearer = BearerTypeSource::ResponseField("/token_type".to_owned());
    let default_lifetime = LifetimeField {
        pointer: "/expires_in".to_owned(),
        encoding: LifetimeEncoding::JsonInteger,
    };
    let (access_pointer, bearer_type, refresh_pointer, access_lifetime, refresh_lifetime, scopes) = match &spec.mapping
    {
        Some(mapping) => (
            mapping.access_pointer.as_str(),
            &mapping.bearer_type,
            mapping.refresh_pointer.as_deref(),
            mapping.access_lifetime.as_ref(),
            mapping.refresh_lifetime.as_ref(),
            mapping.scopes.as_ref(),
        ),
        None => (
            "/access_token",
            &default_bearer,
            Some("/refresh_token"),
            Some(&default_lifetime),
            None,
            None,
        ),
    };

    let access_token = required_string(&document, access_pointer)?;
    match bearer_type {
        BearerTypeSource::ResponseField(pointer) => {
            let token_type = required_string(&document, pointer)?;
            require_bearer(&token_type)?;
        }
        BearerTypeSource::DocumentedBearer => {
            if let Some(value) = optional(&document, "/token_type")? {
                let token_type = value.as_nonempty_string()?;
                require_bearer(&token_type)?;
            }
        }
    }
    let refresh_token = match refresh_pointer {
        Some(pointer) => optional(&document, pointer)?
            .map(|value| value.as_nonempty_string())
            .transpose()?,
        None => None,
    };
    let access_expiry = match access_lifetime {
        Some(field) => match optional(&document, &field.pointer)? {
            Some(value) => AccessExpiry {
                evidence: Some(Evidence::ReportedExpiresAt(Box::new(timestamp(
                    now.checked_add(parse_lifetime(value, field.encoding)?)
                        .ok_or(ResponseFailure::Malformed)?,
                )?))),
            },
            None => expiry_from_policy(spec.omitted_access_expiry, now)?,
        },
        None => expiry_from_policy(spec.omitted_access_expiry, now)?,
    };
    let refresh_token_expires_at = match refresh_lifetime {
        Some(field) => match optional(&document, &field.pointer)? {
            Some(value) => Some(
                now.checked_add(parse_lifetime(value, field.encoding)?)
                    .ok_or(ResponseFailure::Malformed)?,
            ),
            None => None,
        },
        None => None,
    };
    let earliest_refresh_at = if spec.read_earliest_refresh_at {
        optional(&document, "/earliest_refresh_at")?
            .map(|value| {
                UNIX_EPOCH
                    .checked_add(parse_lifetime(value, LifetimeEncoding::JsonInteger)?)
                    .ok_or(ResponseFailure::Malformed)
            })
            .transpose()?
    } else {
        None
    };
    let granted_scope = match scopes {
        Some(field) => optional(&document, &field.pointer)?
            .map(|value| parse_scope_value(value, field.encoding, spec.scope_normalization, spec.scope_separator))
            .transpose()?,
        None if spec.mapping.is_none() => optional(&document, "/scope")?
            .map(|value| {
                parse_scope_value(
                    value,
                    ScopeEncoding::SpaceDelimitedString,
                    spec.scope_normalization,
                    spec.scope_separator,
                )
            })
            .transpose()?,
        None => None,
    };
    let issued_token_type = match expected_issued_token_type {
        Some(expected) => {
            let actual = required_string(&document, "/issued_token_type")?;
            if actual != expected {
                return Err(ResponseFailure::Malformed);
            }
            Some(actual)
        }
        None => None,
    };
    Ok(ProviderTokens {
        access_token: SecretString::new(access_token).map_err(|_| ResponseFailure::Malformed)?,
        refresh_token: refresh_token
            .map(SecretString::new)
            .transpose()
            .map_err(|_| ResponseFailure::Malformed)?,
        access_expiry,
        refresh_token_expires_at,
        earliest_refresh_at,
        granted_scope,
        issued_token_type,
    })
}

pub(crate) fn parse_error_response(status: u16, retry_after: Option<Duration>, body: &[u8]) -> ProviderRefusal {
    if status == 429 {
        return ProviderRefusal::RateLimited { retry_after };
    }
    let code = parse_json(body)
        .ok()
        .and_then(|document| {
            optional(&document, "/error")
                .ok()
                .flatten()
                .and_then(|value| value.as_string().ok())
        })
        .unwrap_or_default();
    match code.as_str() {
        "invalid_grant" => ProviderRefusal::InvalidGrant,
        "invalid_client" => ProviderRefusal::ClientAuthentication,
        "invalid_request" => ProviderRefusal::Rejected {
            error: TokenEndpointError::InvalidRequest,
        },
        "unauthorized_client" => ProviderRefusal::Rejected {
            error: TokenEndpointError::UnauthorizedClient,
        },
        "unsupported_grant_type" => ProviderRefusal::Rejected {
            error: TokenEndpointError::UnsupportedGrantType,
        },
        "invalid_scope" => ProviderRefusal::Rejected {
            error: TokenEndpointError::InvalidScope,
        },
        "invalid_target" => ProviderRefusal::Rejected {
            error: TokenEndpointError::InvalidTarget,
        },
        _ => ProviderRefusal::Rejected {
            error: TokenEndpointError::Other,
        },
    }
}

fn require_bearer(token_type: &str) -> Result<(), ResponseFailure> {
    if token_type.eq_ignore_ascii_case("Bearer") {
        Ok(())
    } else {
        Err(ResponseFailure::Malformed)
    }
}

fn expiry_from_policy(policy: AccessExpiryPolicy, now: SystemTime) -> Result<AccessExpiry, ResponseFailure> {
    let evidence = match policy {
        AccessExpiryPolicy::Reject => return Err(ResponseFailure::Malformed),
        AccessExpiryPolicy::Unknown => Evidence::Unknown(Box::default()),
        AccessExpiryPolicy::NonExpiring => Evidence::NonExpiring(Box::default()),
        AccessExpiryPolicy::Documented(lifetime) => Evidence::DocumentedExpiresAt(Box::new(timestamp(
            now.checked_add(lifetime).ok_or(ResponseFailure::Malformed)?,
        )?)),
    };
    Ok(AccessExpiry {
        evidence: Some(evidence),
    })
}

fn timestamp(time: SystemTime) -> Result<Timestamp, ResponseFailure> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ResponseFailure::Malformed)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| ResponseFailure::Malformed)?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| ResponseFailure::Malformed)?,
        ..Default::default()
    })
}

fn parse_lifetime(value: &JValue, encoding: LifetimeEncoding) -> Result<Duration, ResponseFailure> {
    let seconds = match (value, encoding) {
        (JValue::Number(JNumber::U64(seconds)), LifetimeEncoding::JsonInteger) => *seconds,
        (JValue::Number(JNumber::I64(seconds)), LifetimeEncoding::JsonInteger) if *seconds >= 0 => *seconds as u64,
        (JValue::String(text), LifetimeEncoding::DecimalString) => {
            if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(ResponseFailure::Malformed);
            }
            text.parse::<u64>().map_err(|_| ResponseFailure::Malformed)?
        }
        _ => return Err(ResponseFailure::Malformed),
    };
    Ok(Duration::from_secs(seconds))
}

fn parse_scope_value(
    value: &JValue,
    encoding: ScopeEncoding,
    normalization: ScopeNormalization,
    separator: ScopeSeparator,
) -> Result<Vec<String>, ResponseFailure> {
    let scopes = match (value, encoding) {
        (JValue::Array(values), ScopeEncoding::StringArray) => values
            .iter()
            .map(|value| match value {
                JValue::String(scope) if valid_scope_token(scope) => Ok(scope.clone()),
                _ => Err(ResponseFailure::Malformed),
            })
            .collect::<Result<Vec<_>, _>>()?,
        (JValue::String(text), ScopeEncoding::DelimitedString) => split_scopes(text, separator)?,
        (JValue::String(text), ScopeEncoding::SpaceDelimitedString) => split_scopes(text, ScopeSeparator::Space)?,
        (JValue::String(text), ScopeEncoding::CommaDelimitedString) => split_scopes(text, ScopeSeparator::Comma)?,
        _ => return Err(ResponseFailure::Malformed),
    };
    let mut normalized = HashSet::new();
    for scope in &scopes {
        let key = match normalization {
            ScopeNormalization::Exact => scope.clone(),
            ScopeNormalization::AsciiCaseInsensitive => scope.to_ascii_lowercase(),
        };
        if !normalized.insert(key) {
            return Err(ResponseFailure::Malformed);
        }
    }
    Ok(scopes)
}

fn split_scopes(text: &str, separator: ScopeSeparator) -> Result<Vec<String>, ResponseFailure> {
    let delimiter = match separator {
        ScopeSeparator::Space => ' ',
        ScopeSeparator::Comma => ',',
    };
    let scopes: Vec<String> = text.split(delimiter).map(str::to_owned).collect();
    if scopes.iter().any(|scope| !valid_scope_token(scope)) {
        return Err(ResponseFailure::Malformed);
    }
    Ok(scopes)
}

fn required_string(document: &JValue, pointer: &str) -> Result<String, ResponseFailure> {
    optional(document, pointer)?
        .ok_or(ResponseFailure::Malformed)?
        .as_nonempty_string()
}

pub(crate) fn optional<'a>(document: &'a JValue, pointer: &str) -> Result<Option<&'a JValue>, ResponseFailure> {
    if !valid_pointer(pointer) {
        return Err(ResponseFailure::Malformed);
    }
    let mut current = document;
    for raw in pointer.split('/').skip(1) {
        let token = decode_pointer_token(raw)?;
        current = match current {
            JValue::Object(entries) => match entries.iter().find(|(key, _)| *key == token) {
                Some((_, value)) => value,
                None => return Ok(None),
            },
            JValue::Array(values) => {
                if token.is_empty() || (token.len() > 1 && token.starts_with('0')) {
                    return Ok(None);
                }
                let index = token.parse::<usize>().map_err(|_| ResponseFailure::Malformed)?;
                match values.get(index) {
                    Some(value) => value,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
    }
    Ok(Some(current))
}

fn decode_pointer_token(raw: &str) -> Result<String, ResponseFailure> {
    let mut decoded = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(character) = chars.next() {
        if character == '~' {
            match chars.next() {
                Some('0') => decoded.push('~'),
                Some('1') => decoded.push('/'),
                _ => return Err(ResponseFailure::Malformed),
            }
        } else {
            decoded.push(character);
        }
    }
    Ok(decoded)
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) enum JNumber {
    I64(i64),
    U64(u64),
    F64(f64),
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) enum JValue {
    Null,
    Bool(bool),
    Number(JNumber),
    String(String),
    Array(Vec<JValue>),
    Object(Vec<(String, JValue)>),
}

impl JValue {
    fn as_string(&self) -> Result<String, ResponseFailure> {
        match self {
            Self::String(value) => Ok(value.clone()),
            _ => Err(ResponseFailure::Malformed),
        }
    }

    pub(crate) fn as_nonempty_string(&self) -> Result<String, ResponseFailure> {
        match self {
            Self::String(value) if !value.is_empty() => Ok(value.clone()),
            _ => Err(ResponseFailure::Malformed),
        }
    }
}

pub(crate) fn parse_json_document(bytes: &[u8]) -> Result<JValue, ResponseFailure> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(ResponseFailure::Malformed);
    }
    parse_json(bytes)
}

fn parse_json(bytes: &[u8]) -> Result<JValue, ResponseFailure> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = JSeed { depth: 0 }
        .deserialize(&mut deserializer)
        .map_err(|_| ResponseFailure::Malformed)?;
    deserializer.end().map_err(|_| ResponseFailure::Malformed)?;
    Ok(value)
}

struct JSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for JSeed {
    type Value = JValue;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if self.depth > MAX_JSON_DEPTH {
            return Err(de::Error::custom("json nesting is too deep"));
        }
        deserializer.deserialize_any(JVisitor { depth: self.depth })
    }
}

struct JVisitor {
    depth: usize,
}

impl<'de> Visitor<'de> for JVisitor {
    type Value = JValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(JValue::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(JValue::Number(JNumber::I64(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(JValue::Number(JNumber::U64(value)))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(JValue::Number(JNumber::F64(value)))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(JValue::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(JValue::String(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(JValue::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(JValue::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        JSeed { depth: self.depth }.deserialize(deserializer)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(JSeed { depth: self.depth + 1 })? {
            values.push(value);
        }
        Ok(JValue::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut entries = Vec::new();
        let mut keys = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) {
                return Err(de::Error::custom("duplicate JSON member"));
            }
            let value = map.next_value_seed(JSeed { depth: self.depth + 1 })?;
            entries.push((key, value));
        }
        Ok(JValue::Object(entries))
    }
}

#[must_use]
pub(crate) const fn uncertainty_for(reason: UncertaintyReason, replay_safe: bool) -> super::ProviderUncertainty {
    super::ProviderUncertainty { reason, replay_safe }
}

/// Sends one token-endpoint request and maps the transport/status outcome.
/// A 2xx response is returned unparsed so the caller can apply its own
/// malformed-success rule.
pub(crate) async fn execute<H: ProviderHttp>(
    http: &H,
    request: ProviderHttpRequest,
    replay_safe: bool,
) -> Result<super::egress::ProviderHttpResponse, ProviderGrantError> {
    match http.post(request).await {
        Ok(response) if (200..300).contains(&response.status) => Ok(response),
        Ok(response) if response.status == 429 => Err(ProviderGrantError::Refused(ProviderRefusal::RateLimited {
            retry_after: response.retry_after,
        })),
        Ok(response) if (400..500).contains(&response.status) => Err(ProviderGrantError::Refused(
            parse_error_response(response.status, response.retry_after, &response.body),
        )),
        Ok(response) if (500..600).contains(&response.status) => Err(ProviderGrantError::OutcomeUnknown(
            uncertainty_for(UncertaintyReason::ServerError(response.status), replay_safe),
        )),
        Ok(response) if !replay_safe => Err(ProviderGrantError::OutcomeUnknown(uncertainty_for(
            UncertaintyReason::UnexpectedStatus(response.status),
            false,
        ))),
        Ok(_) => Err(ProviderGrantError::Refused(ProviderRefusal::InvalidResponse)),
        Err(ProviderHttpError::Refused(error)) => Err(ProviderGrantError::Endpoint(error)),
        Err(error @ ProviderHttpError::Unreachable) => Err(ProviderGrantError::Unreachable(error)),
        Err(ProviderHttpError::NoResponse) => Err(ProviderGrantError::OutcomeUnknown(uncertainty_for(
            UncertaintyReason::NoResponse,
            replay_safe,
        ))),
        Err(ProviderHttpError::ResponseTooLarge) => Err(ProviderGrantError::OutcomeUnknown(uncertainty_for(
            UncertaintyReason::ResponseTooLarge,
            replay_safe,
        ))),
    }
}

pub(crate) fn malformed_success(replay_safe: bool) -> ProviderGrantError {
    if replay_safe {
        ProviderGrantError::Refused(ProviderRefusal::InvalidResponse)
    } else {
        ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
            reason: UncertaintyReason::MalformedSuccess,
            replay_safe,
        })
    }
}

mod constants;
use constants::JWT_BEARER_ASSERTION_TYPE;
use constants::MAX_JSON_DEPTH;
use constants::MAX_RESPONSE_BYTES;
pub(crate) use constants::TOKEN_REQUEST_TIMEOUT;
