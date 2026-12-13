//! Protected payload envelope, canonical values, keyring, and codec.
//!
//! This module implements the cross-SDK payload protection contract. It is
//! compiled only with the `payload-protection` feature.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};

use crate::error::{ClientError, Result};
use crate::wire::Value;

pub const ENVELOPE_VERSION: u64 = 1;
pub const ENVELOPE_ALGORITHM: &str = "A256GCM";
pub const KEY_ALIAS_HEADER: &str = "durable-nats:key-alias";
pub const ERROR_HEADER: &str = "workflow:error";
pub const SIGNAL_FIELD: &str = "signal";
pub const FINGERPRINT_PREFIX: &str = "v1.";

const MAX_SAFE_INTEGER: u64 = (1_u64 << 53) - 1;
const MAX_CANONICAL_DEPTH: usize = 512;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

pub const ERROR_KINDS: &[&str] = &[
    "application",
    "interrupted",
    "invalid_input",
    "payload_too_large",
    "retry_policy_mismatch",
    "decode_failed",
    "protection_failed",
];

pub const ALLOWED_TAGS: &[&str] = &[
    "workflow:target",
    "workflow:invoke",
    "workflow:fn",
    "workflow:fn-version",
    "workflow:origin",
    "workflow:parent",
    "workflow:run",
    "workflow:branch",
    "workflow:prefix",
    "workflow:schedule",
    "workflow:timer",
    "workflow:delay",
    "workflow:external",
    "workflow:scope",
    "workflow:version",
    "workflow:marker",
    "workflow:args",
];

/// Whether a Value is the protocol's empty marker.
pub fn is_empty_value(value: &Value) -> bool {
    value.data.is_none()
        && value
            .headers
            .as_ref()
            .is_none_or(std::collections::HashMap::is_empty)
}

/// Whether a settlement is an engine lifecycle outcome.
///
/// Engine timeout and cancellation settlements carry an empty Value. They
/// are lifecycle outcomes, not application failures, and must never be
/// decoded as protected payloads.
pub fn is_lifecycle_settlement(state: &str, value: &Value) -> bool {
    matches!(state, "rejected_timedout" | "rejected_canceled") && is_empty_value(value)
}

/// The Value role bound into the associated data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Param,
    Value,
    Signal,
}

impl Field {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Param => "param",
            Self::Value => "value",
            Self::Signal => SIGNAL_FIELD,
        }
    }

    fn is_promise(self) -> bool {
        matches!(self, Self::Param | Self::Value)
    }
}

/// The settlement outcome a Value belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Resolved,
    Rejected,
}

impl Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Rejected => "rejected",
        }
    }
}

/// Signal identity used as the associated-data binding for a signal payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignalIdentity {
    pub inbox: String,
    pub signal: String,
    pub message_id: String,
}

impl SignalIdentity {
    pub fn new(
        inbox: impl Into<String>,
        signal: impl Into<String>,
        message_id: impl Into<String>,
    ) -> Self {
        Self {
            inbox: inbox.into(),
            signal: signal.into(),
            message_id: message_id.into(),
        }
    }

    pub fn binding(&self) -> Vec<u8> {
        make_signal_binding(&self.inbox, &self.signal, &self.message_id)
    }

    /// Error-context representation. This is not part of the AAD.
    pub fn error_id(&self) -> String {
        let identity = serde_json::to_string(&[
            self.inbox.as_str(),
            self.signal.as_str(),
            self.message_id.as_str(),
        ])
        .unwrap_or_else(|_| "[]".to_owned());
        format!("signal:{identity}")
    }
}

/// Configuration validation failure. Key bytes are never included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionConfigError(String);

impl ProtectionConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for ProtectionConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProtectionConfigError {}

/// A validated opaque key alias.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyAlias(String);

impl KeyAlias {
    pub fn parse(value: impl Into<String>) -> std::result::Result<Self, ProtectionConfigError> {
        let value = value.into();
        let bytes = value.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= 64
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'));
        if valid {
            Ok(Self(value))
        } else {
            Err(ProtectionConfigError::new("key alias is invalid"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for KeyAlias {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

macro_rules! key_type {
    ($name:ident) => {
        #[derive(Clone)]
        pub struct $name([u8; 32]);

        impl $name {
            pub fn new(
                bytes: impl AsRef<[u8]>,
            ) -> std::result::Result<Self, ProtectionConfigError> {
                let bytes = bytes.as_ref();
                let array: [u8; 32] = bytes.try_into().map_err(|_| {
                    ProtectionConfigError::new(concat!(
                        stringify!($name),
                        " must be exactly 32 bytes"
                    ))
                })?;
                Ok(Self(array))
            }

            pub fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }

        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                constant_time_eq(&self.0, &other.0)
            }
        }

        impl Eq for $name {}
    };
}

key_type!(EncryptionKey);
key_type!(FingerprintKey);

/// One keyring entry. The encryption and fingerprint keys are independent.
#[derive(Debug, Clone)]
pub struct KeyEntry {
    encryption_key: EncryptionKey,
    fingerprint_key: FingerprintKey,
    read_only: bool,
}

impl KeyEntry {
    pub fn new(
        encryption_key: impl AsRef<[u8]>,
        fingerprint_key: impl AsRef<[u8]>,
        read_only: bool,
    ) -> std::result::Result<Self, ProtectionConfigError> {
        let encryption_key = EncryptionKey::new(encryption_key)?;
        let fingerprint_key = FingerprintKey::new(fingerprint_key)?;
        if encryption_key.as_bytes() == fingerprint_key.as_bytes() {
            return Err(ProtectionConfigError::new(
                "encryption and fingerprint keys must differ",
            ));
        }
        Ok(Self {
            encryption_key,
            fingerprint_key,
            read_only,
        })
    }

    pub fn encryption_key(&self) -> &EncryptionKey {
        &self.encryption_key
    }

    pub fn fingerprint_key(&self) -> &FingerprintKey {
        &self.fingerprint_key
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }
}

/// Validated keyring for one origin.
#[derive(Debug, Clone)]
pub struct OriginProtection {
    current: KeyAlias,
    keys: BTreeMap<KeyAlias, KeyEntry>,
}

impl OriginProtection {
    pub fn new(
        current: KeyAlias,
        keys: BTreeMap<KeyAlias, KeyEntry>,
    ) -> std::result::Result<Self, ProtectionConfigError> {
        let current_entry = keys
            .get(&current)
            .ok_or_else(|| ProtectionConfigError::new("current key alias is missing"))?;
        if current_entry.read_only {
            return Err(ProtectionConfigError::new(
                "current key entry must be writable",
            ));
        }
        let writable = keys.values().filter(|entry| !entry.read_only).count();
        if writable != 1 {
            return Err(ProtectionConfigError::new(
                "exactly one current writable key is required",
            ));
        }
        Ok(Self { current, keys })
    }

    pub fn current(&self) -> &KeyAlias {
        &self.current
    }

    pub fn keys(&self) -> &BTreeMap<KeyAlias, KeyEntry> {
        &self.keys
    }

    pub fn key(&self, alias: &KeyAlias) -> Option<&KeyEntry> {
        self.keys.get(alias)
    }
}

/// Public payload-protection configuration for one or more origins.
#[derive(Debug, Clone)]
pub struct PayloadProtection {
    origins: BTreeMap<String, OriginProtection>,
    failure_stacks: bool,
}

impl PayloadProtection {
    pub fn new(
        origins: BTreeMap<String, OriginProtection>,
    ) -> std::result::Result<Self, ProtectionConfigError> {
        if origins.is_empty() {
            return Err(ProtectionConfigError::new(
                "payload protection requires at least one origin",
            ));
        }
        if origins.keys().any(|origin| origin.is_empty()) {
            return Err(ProtectionConfigError::new(
                "origin must be a non-empty string",
            ));
        }
        Ok(Self {
            origins,
            failure_stacks: false,
        })
    }

    pub fn single(origin: impl Into<String>, protection: OriginProtection) -> Self {
        Self {
            origins: BTreeMap::from([(origin.into(), protection)]),
            failure_stacks: false,
        }
    }

    pub fn with_failure_stacks(mut self, failure_stacks: bool) -> Self {
        self.failure_stacks = failure_stacks;
        self
    }

    pub fn origins(&self) -> &BTreeMap<String, OriginProtection> {
        &self.origins
    }

    pub fn for_origin(&self, origin: &str) -> Option<&OriginProtection> {
        self.origins.get(origin)
    }

    pub fn failure_stacks(&self) -> bool {
        self.failure_stacks
    }
}

/// Protected codec bound to one origin's keyring.
#[derive(Debug, Clone)]
pub struct ProtectedCodec {
    origin: String,
    protection: OriginProtection,
    failure_stacks: bool,
}

impl ProtectedCodec {
    pub fn new(origin: impl Into<String>, protection: &PayloadProtection) -> Result<Self> {
        let origin = origin.into();
        let origin_protection = protection.for_origin(&origin).ok_or_else(|| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "protection_not_configured",
                None,
                &origin,
                None,
                None,
            )
        })?;
        Ok(Self {
            origin,
            protection: origin_protection.clone(),
            failure_stacks: protection.failure_stacks(),
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn current_alias(&self) -> &KeyAlias {
        self.protection.current()
    }

    pub fn failure_stacks(&self) -> bool {
        self.failure_stacks
    }

    pub fn keyring(&self) -> &BTreeMap<KeyAlias, KeyEntry> {
        self.protection.keys()
    }

    pub fn open(
        &self,
        value: &JsonValue,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
    ) -> Result<OpenedValue> {
        open_protected_value(
            value,
            &self.origin,
            self.protection.keys(),
            promise_id,
            field,
            outcome,
            signal,
        )
    }

    pub fn open_wire(
        &self,
        value: &Value,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
    ) -> Result<OpenedValue> {
        let json = serde_json::to_value(value).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_value",
                None,
                &self.origin,
                Some(field),
                Some(promise_id),
            )
        })?;
        self.open(&json, promise_id, field, outcome, signal)
    }

    fn ensure_origin(&self, origin: &str, field: Field, promise_id: &str) -> Result<()> {
        if origin == self.origin {
            return Ok(());
        }
        Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_value",
            None,
            &self.origin,
            Some(field),
            Some(promise_id),
        ))
    }

    /// Open a Value while naming the origin expected by the caller.
    pub fn open_with_origin(
        &self,
        origin: &str,
        value: &JsonValue,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
    ) -> Result<OpenedValue> {
        self.ensure_origin(origin, field, promise_id)?;
        self.open(value, promise_id, field, outcome, signal)
    }

    /// Seal bytes while naming the origin expected by the caller.
    #[allow(clippy::too_many_arguments)]
    pub fn seal_bytes_with_origin(
        &self,
        origin: &str,
        plaintext: &[u8],
        promise_id: &str,
        field: Field,
        nonce: &[u8],
        alias: &KeyAlias,
        extra_headers: Option<&HashMap<String, String>>,
        signal: Option<&SignalIdentity>,
    ) -> Result<SealedValue> {
        self.ensure_origin(origin, field, promise_id)?;
        self.seal_bytes(
            plaintext,
            promise_id,
            field,
            nonce,
            alias,
            extra_headers,
            signal,
        )
    }

    /// Seal a logical Value while naming the origin expected by the caller.
    #[allow(clippy::too_many_arguments)]
    pub fn seal_logical_with_origin(
        &self,
        origin: &str,
        value: &JsonValue,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
        extra_headers: Option<&HashMap<String, String>>,
    ) -> Result<Value> {
        self.ensure_origin(origin, field, promise_id)?;
        self.seal_logical(value, promise_id, field, outcome, signal, extra_headers)
    }

    pub fn decode(
        &self,
        value: &JsonValue,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
    ) -> Result<JsonValue> {
        let opened = self.open(value, promise_id, field, outcome, signal)?;
        self.decode_opened(opened, promise_id, field, outcome)
    }

    fn decode_opened(
        &self,
        opened: OpenedValue,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
    ) -> Result<JsonValue> {
        let decoded = canonical_decode(&opened.plaintext).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                Some(opened.alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            )
        })?;
        if outcome == Some(Outcome::Rejected) && !has_failure_shape(&decoded) {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                Some(opened.alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            ));
        }
        Ok(decoded)
    }

    pub fn decode_wire(
        &self,
        value: &Value,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
    ) -> Result<JsonValue> {
        let opened = self.open_wire(value, promise_id, field, outcome, signal)?;
        self.decode_opened(opened, promise_id, field, outcome)
    }

    fn normalize_argument_value(&self, value: &Value, promise_id: &str) -> Result<Value> {
        let Some(logical) = crate::codec::decode::<JsonValue>(value)? else {
            return Ok(value.clone());
        };
        let canonical = canonical_encode(&logical).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                None,
                &self.origin,
                Some(Field::Param),
                Some(promise_id),
            )
        })?;
        let normalized = canonical_decode(&canonical).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                None,
                &self.origin,
                Some(Field::Param),
                Some(promise_id),
            )
        })?;
        crate::codec::encode(&normalized)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn seal_bytes(
        &self,
        plaintext: &[u8],
        promise_id: &str,
        field: Field,
        nonce: &[u8],
        alias: &KeyAlias,
        extra_headers: Option<&HashMap<String, String>>,
        signal: Option<&SignalIdentity>,
    ) -> Result<SealedValue> {
        let entry = self.protection.keys().get(alias).ok_or_else(|| {
            protection_error(
                ProtectionErrorKind::KeyNotFound,
                "key_not_found",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            )
        })?;
        if entry.read_only {
            return Err(protection_error(
                ProtectionErrorKind::KeyNotFound,
                "key_not_found",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            ));
        }
        seal_protected_value(
            plaintext,
            &self.origin,
            promise_id,
            field,
            alias,
            entry.encryption_key(),
            nonce,
            extra_headers,
            signal,
        )
    }

    pub fn seal_logical(
        &self,
        value: &JsonValue,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
        extra_headers: Option<&HashMap<String, String>>,
    ) -> Result<Value> {
        let alias = self.protection.current();
        let has_error_header =
            extra_headers.is_some_and(|headers| headers.contains_key(ERROR_HEADER));
        if has_error_header && (field == Field::Param || outcome == Some(Outcome::Resolved)) {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "forbidden_clear_metadata",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            ));
        }
        if outcome == Some(Outcome::Rejected) && !has_error_header {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "forbidden_clear_metadata",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            ));
        }
        if outcome == Some(Outcome::Rejected) && !has_failure_shape(value) {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            ));
        }
        let entry = self.protection.keys().get(alias).ok_or_else(|| {
            protection_error(
                ProtectionErrorKind::KeyNotFound,
                "key_not_found",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            )
        })?;
        if entry.read_only {
            return Err(protection_error(
                ProtectionErrorKind::KeyNotFound,
                "key_not_found",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            ));
        }
        let plaintext = canonical_encode(value).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                Some(alias.as_str()),
                &self.origin,
                Some(field),
                Some(promise_id),
            )
        })?;
        let nonce = if field == Field::Signal {
            let binding = signal.ok_or_else(|| {
                protection_error(
                    ProtectionErrorKind::UnsupportedEnvelope,
                    "invalid_field",
                    Some(alias.as_str()),
                    &self.origin,
                    Some(field),
                    Some(promise_id),
                )
            })?;
            derive_signal_nonce(
                alias,
                &self.origin,
                &binding.binding(),
                &plaintext,
                entry.fingerprint_key(),
            )
            .to_vec()
        } else {
            random_nonce().to_vec()
        };
        let sealed = self.seal_bytes(
            &plaintext,
            promise_id,
            field,
            &nonce,
            alias,
            extra_headers,
            signal,
        )?;
        Ok(sealed.value)
    }

    pub fn encode_failure(
        &self,
        failure: &JsonValue,
        error_kind: &str,
        promise_id: &str,
    ) -> Result<Value> {
        if !ERROR_KINDS.contains(&error_kind) {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "forbidden_clear_metadata",
                None,
                &self.origin,
                Some(Field::Value),
                Some(promise_id),
            ));
        }
        let logical = failure_object(failure, self.failure_stacks);
        let mut headers = HashMap::new();
        headers.insert(ERROR_HEADER.to_owned(), error_kind.to_owned());
        self.seal_logical(
            &logical,
            promise_id,
            Field::Value,
            Some(Outcome::Rejected),
            None,
            Some(&headers),
        )
    }

    pub fn fingerprint(&self, arguments: &JsonValue, alias: Option<&KeyAlias>) -> Result<String> {
        let alias = alias.unwrap_or_else(|| self.protection.current());
        let entry = self.protection.keys().get(alias).ok_or_else(|| {
            protection_error(
                ProtectionErrorKind::KeyNotFound,
                "key_not_found",
                Some(alias.as_str()),
                &self.origin,
                None,
                None,
            )
        })?;
        fingerprint_value(arguments, alias, &self.origin, entry.fingerprint_key())
    }

    pub fn verify_fingerprint(&self, recorded: &str, arguments: &JsonValue) -> Result<bool> {
        verify_fingerprint(recorded, arguments, &self.origin, self.protection.keys())
    }

    /// Alias named by a recorded fingerprint.
    pub fn fingerprint_alias(&self, recorded: &str) -> Result<KeyAlias> {
        parse_fingerprint(recorded, &self.origin, self.protection.keys()).map(|(alias, _)| alias)
    }

    pub fn validate_tags(&self, tags: &HashMap<String, String>) -> Result<()> {
        validate_tags(tags, &self.origin, self.protection.keys())
    }

    pub fn redact(&self, value: &Value, field: Option<Field>) -> JsonValue {
        redact_value(value, field)
    }
}

/// Codec selected for one origin.
#[derive(Debug, Clone, Default)]
pub enum PayloadCodec {
    #[default]
    Clear,
    Protected(ProtectedCodec),
}

impl PayloadCodec {
    pub fn for_origin(origin: &str, protection: Option<&PayloadProtection>) -> Result<Self> {
        match protection {
            None => Ok(Self::Clear),
            Some(protection) => Ok(Self::Protected(ProtectedCodec::new(origin, protection)?)),
        }
    }

    pub fn is_protected(&self) -> bool {
        matches!(self, Self::Protected(_))
    }

    pub fn protected(&self) -> Option<&ProtectedCodec> {
        match self {
            Self::Protected(codec) => Some(codec),
            Self::Clear => None,
        }
    }

    pub fn encode_logical(&self, value: &JsonValue) -> Result<Value> {
        match self {
            Self::Clear => crate::codec::encode(value),
            Self::Protected(_) => Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_value",
                None,
                "",
                None,
                None,
            )),
        }
    }

    pub fn decode_logical(
        &self,
        value: &Value,
        promise_id: &str,
        field: Field,
    ) -> Result<JsonValue> {
        match self {
            Self::Clear => Ok(crate::codec::decode::<JsonValue>(value)?.unwrap_or(JsonValue::Null)),
            Self::Protected(codec) => {
                let outcome = match field {
                    Field::Value => Some(Outcome::Resolved),
                    _ => None,
                };
                codec.decode_wire(value, promise_id, field, outcome, None)
            }
        }
    }

    pub fn validate_tags(&self, tags: &HashMap<String, String>) -> Result<()> {
        match self {
            Self::Clear => Ok(()),
            Self::Protected(codec) => codec.validate_tags(tags),
        }
    }

    pub fn fingerprint(&self, arguments: &JsonValue) -> Result<String> {
        match self {
            Self::Clear => {
                use sha2::{Digest, Sha256};
                let canonical = serde_json::to_vec(arguments)?;
                Ok(format!("{:x}", Sha256::digest(canonical)))
            }
            Self::Protected(codec) => codec.fingerprint(arguments, None),
        }
    }

    pub fn verify_fingerprint(&self, recorded: &str, arguments: &JsonValue) -> Result<bool> {
        match self {
            Self::Clear => {
                if recorded.starts_with(FINGERPRINT_PREFIX) {
                    return Err(protection_error(
                        ProtectionErrorKind::UnsupportedEnvelope,
                        "protection_not_configured",
                        None,
                        "",
                        None,
                        None,
                    ));
                }
                Ok(self.fingerprint(arguments)? == recorded)
            }
            Self::Protected(codec) => codec.verify_fingerprint(recorded, arguments),
        }
    }

    pub fn redact(&self, value: &Value, field: Option<Field>) -> JsonValue {
        match self {
            Self::Clear => serde_json::to_value(value).unwrap_or(JsonValue::Null),
            Self::Protected(codec) => codec.redact(value, field),
        }
    }

    /// Normalize decoded argument Values through canonical encoding.
    ///
    /// Local execution and a remote worker must observe the same logical
    /// arguments. Canonical encoding normalizes numbers, so an argument
    /// encoded from `2.0` is observed as `2` on both paths.
    pub fn normalize_argument_values(
        &self,
        values: Vec<Value>,
        promise_id: &str,
    ) -> Result<Vec<Value>> {
        match self {
            Self::Clear => Ok(values),
            Self::Protected(codec) => values
                .into_iter()
                .map(|value| codec.normalize_argument_value(&value, promise_id))
                .collect(),
        }
    }

    /// Encode a clear wire Value as the param of a new promise.
    pub fn prepare_param(&self, value: &Value, promise_id: &str) -> Result<Value> {
        let Self::Protected(codec) = self else {
            return Ok(value.clone());
        };
        if value
            .headers
            .as_ref()
            .is_some_and(|headers| headers.contains_key(KEY_ALIAS_HEADER))
        {
            codec.decode_wire(value, promise_id, Field::Param, None, None)?;
            return Ok(value.clone());
        }
        if value
            .headers
            .as_ref()
            .is_some_and(|headers| !headers.is_empty())
        {
            return Err(forbidden_metadata(&codec.origin, Field::Param, promise_id));
        }
        if value.data.as_deref().is_none_or(str::is_empty) {
            return codec.seal_logical(
                &JsonValue::Null,
                promise_id,
                Field::Param,
                None,
                None,
                None,
            );
        }
        let logical = clear_value_to_json(value).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_value",
                None,
                &codec.origin,
                Some(Field::Param),
                Some(promise_id),
            )
        })?;
        codec.seal_logical(&logical, promise_id, Field::Param, None, None, None)
    }

    /// Encode a logical value as a param, including an explicit application
    /// null.
    pub fn prepare_logical_param(&self, logical: &JsonValue, promise_id: &str) -> Result<Value> {
        match self {
            Self::Clear => crate::codec::encode(logical),
            Self::Protected(codec) => {
                codec.seal_logical(logical, promise_id, Field::Param, None, None, None)
            }
        }
    }

    /// Encode a clear wire Value for settlement.
    pub fn prepare_settlement(
        &self,
        promise_id: &str,
        state: &str,
        value: &Value,
    ) -> Result<Value> {
        let Self::Protected(codec) = self else {
            return Ok(value.clone());
        };
        let outcome = match state {
            "resolved" => Outcome::Resolved,
            "rejected" | "rejected_canceled" | "rejected_timedout" => Outcome::Rejected,
            _ => {
                return Err(protection_error(
                    ProtectionErrorKind::UnsupportedEnvelope,
                    "invalid_value",
                    None,
                    &codec.origin,
                    Some(Field::Value),
                    Some(promise_id),
                ))
            }
        };
        if value
            .headers
            .as_ref()
            .is_some_and(|headers| headers.contains_key(KEY_ALIAS_HEADER))
        {
            codec.decode_wire(value, promise_id, Field::Value, Some(outcome), None)?;
            return Ok(value.clone());
        }
        if let Some(headers) = &value.headers {
            for name in headers.keys() {
                if name == ERROR_HEADER {
                    continue;
                }
                if matches!(
                    name.as_str(),
                    "error"
                        | "workflow:decode_field"
                        | "workflow:payload_operation"
                        | "workflow:payload_size"
                        | "workflow:payload_limit"
                        | "workflow:payload_kind"
                ) {
                    continue;
                }
                return Err(forbidden_metadata(&codec.origin, Field::Value, promise_id));
            }
        }
        match outcome {
            Outcome::Resolved => {
                if value
                    .headers
                    .as_ref()
                    .is_some_and(|headers| headers.contains_key(ERROR_HEADER))
                {
                    return Err(forbidden_metadata(&codec.origin, Field::Value, promise_id));
                }
                let logical = match value.data.as_deref() {
                    None | Some("") => JsonValue::Null,
                    Some(_) => clear_value_to_json(value).map_err(|_| {
                        protection_error(
                            ProtectionErrorKind::UnsupportedEnvelope,
                            "invalid_value",
                            None,
                            &codec.origin,
                            Some(Field::Value),
                            Some(promise_id),
                        )
                    })?,
                };
                codec.seal_logical(
                    &logical,
                    promise_id,
                    Field::Value,
                    Some(Outcome::Resolved),
                    None,
                    None,
                )
            }
            Outcome::Rejected => {
                let error_kind = match value
                    .headers
                    .as_ref()
                    .and_then(|headers| headers.get(ERROR_HEADER))
                {
                    Some(kind) if !ERROR_KINDS.contains(&kind.as_str()) => {
                        return Err(forbidden_metadata(&codec.origin, Field::Value, promise_id));
                    }
                    Some(kind) => kind.clone(),
                    None => "application".to_owned(),
                };
                let logical = failure_from_clear_value(value);
                codec.encode_failure(&logical, &error_kind, promise_id)
            }
        }
    }

    /// Decode a stored Value into a clear wire Value for a handler.
    pub fn decode_to_clear(
        &self,
        value: &Value,
        promise_id: &str,
        field: Field,
        outcome: Option<Outcome>,
        signal: Option<&SignalIdentity>,
    ) -> Result<Value> {
        match self {
            Self::Clear => Ok(value.clone()),
            Self::Protected(codec) => {
                let logical = codec.decode_wire(value, promise_id, field, outcome, signal)?;
                crate::codec::encode(&logical)
            }
        }
    }

    /// Decode a rejected Value into a caller-facing message.
    pub fn decode_rejection_message(&self, value: &Value, promise_id: &str) -> Result<String> {
        match self {
            Self::Clear => Ok(value.data.clone().unwrap_or_else(|| "rejected".to_owned())),
            Self::Protected(codec) => {
                let logical = codec.decode_wire(
                    value,
                    promise_id,
                    Field::Value,
                    Some(Outcome::Rejected),
                    None,
                )?;
                Ok(failure_message(&logical))
            }
        }
    }

    /// Decode a rejected Value into the typed caller-facing error.
    pub fn decode_rejection_error(&self, value: &Value, promise_id: &str) -> Result<ClientError> {
        match self {
            Self::Clear => {
                if let Some(error) = crate::error::payload_too_large_from_value(value) {
                    return Ok(error);
                }
                Ok(ClientError::Rejected(
                    value.data.clone().unwrap_or_else(|| "rejected".to_owned()),
                ))
            }
            Self::Protected(codec) => {
                let logical = codec.decode_wire(
                    value,
                    promise_id,
                    Field::Value,
                    Some(Outcome::Rejected),
                    None,
                )?;
                let error_kind = value
                    .headers
                    .as_ref()
                    .and_then(|headers| headers.get(ERROR_HEADER))
                    .map(String::as_str);
                if error_kind == Some("interrupted") {
                    return Ok(ClientError::Interrupted {
                        child_id: promise_id.to_owned(),
                    });
                }
                if error_kind == Some("payload_too_large") {
                    if let Some(error) = payload_too_large_from_logical(&logical) {
                        return Ok(error);
                    }
                }
                Ok(ClientError::Rejected(failure_message(&logical)))
            }
        }
    }
}

fn payload_too_large_from_logical(value: &JsonValue) -> Option<ClientError> {
    let detail = value.get("detail").unwrap_or(value);
    let operation = detail.get("operation")?.as_str()?.to_owned();
    let limit = usize::try_from(detail.get("limit")?.as_u64()?).ok()?;
    let kind = match detail.get("limitKind")?.as_str()? {
        "transport" => crate::error::PayloadLimitKind::Transport,
        "state" => crate::error::PayloadLimitKind::State,
        _ => return None,
    };
    let observed = detail
        .get("size")
        .and_then(JsonValue::as_u64)
        .and_then(|size| usize::try_from(size).ok());
    Some(ClientError::PayloadTooLarge {
        operation,
        observed,
        limit,
        kind,
        status: 400,
    })
}

/// An opened protected envelope.
#[derive(Debug, Clone)]
pub struct OpenedValue {
    pub alias: KeyAlias,
    pub envelope: Envelope,
    pub plaintext: Vec<u8>,
    pub aad: Vec<u8>,
}

/// A sealed protected Value and its envelope material.
#[derive(Debug, Clone)]
pub struct SealedValue {
    pub value: Value,
    pub envelope: Envelope,
    pub aad: Vec<u8>,
}

/// Exact version 1 envelope serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub v: u64,
    pub alg: String,
    pub nonce: String,
    pub ciphertext: String,
    pub tag: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionErrorKind {
    KeyNotFound,
    AuthenticationFailed,
    UnsupportedEnvelope,
}

fn protection_error(
    kind: ProtectionErrorKind,
    reason: &str,
    alias: Option<&str>,
    origin: &str,
    field: Option<Field>,
    promise_id: Option<&str>,
) -> ClientError {
    let reason = reason.to_owned();
    let alias = alias.map(|alias| Box::new(alias.to_owned()));
    let origin = origin.to_owned();
    let field = field.map(|field| field.as_str().to_owned());
    let promise_id = promise_id.map(|promise_id| Box::new(promise_id.to_owned()));
    match kind {
        ProtectionErrorKind::KeyNotFound => ClientError::KeyNotFound {
            reason,
            alias,
            origin,
            field,
            promise_id,
        },
        ProtectionErrorKind::AuthenticationFailed => ClientError::AuthenticationFailed {
            reason,
            alias,
            origin,
            field,
            promise_id,
        },
        ProtectionErrorKind::UnsupportedEnvelope => ClientError::UnsupportedEnvelope {
            reason,
            alias,
            origin,
            field,
            promise_id,
        },
    }
}

fn forbidden_metadata(origin: &str, field: Field, promise_id: &str) -> ClientError {
    protection_error(
        ProtectionErrorKind::UnsupportedEnvelope,
        "forbidden_clear_metadata",
        None,
        origin,
        Some(field),
        Some(promise_id),
    )
}

fn random_nonce() -> [u8; NONCE_LEN] {
    let mut nonce = [0_u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .expect("system random source must be available");
    nonce
}

fn u32_bytes(value: usize) -> std::result::Result<[u8; 4], CanonicalError> {
    let value = u32::try_from(value).map_err(|_| CanonicalError("length exceeds u32"))?;
    Ok(value.to_be_bytes())
}

fn push_field(out: &mut Vec<u8>, bytes: &[u8]) -> std::result::Result<(), CanonicalError> {
    out.extend_from_slice(&u32_bytes(bytes.len())?);
    out.extend_from_slice(bytes);
    Ok(())
}

pub fn make_signal_binding(inbox: &str, signal: &str, message_id: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for value in [inbox, signal, message_id] {
        let _ = push_field(&mut out, value.as_bytes());
    }
    out
}

/// Build the length-prefixed associated data for one Value.
pub fn make_aad(
    alias: &str,
    version: u64,
    algorithm: &str,
    origin: &str,
    promise_id: &str,
    field: Field,
    signal_binding: Option<&[u8]>,
) -> std::result::Result<Vec<u8>, CanonicalError> {
    let mut out = Vec::new();
    out.extend_from_slice(b"DNP1");
    let version = u32::try_from(version).map_err(|_| CanonicalError("version exceeds u32"))?;
    out.extend_from_slice(&version.to_be_bytes());
    push_field(&mut out, alias.as_bytes())?;
    push_field(&mut out, algorithm.as_bytes())?;
    push_field(&mut out, origin.as_bytes())?;
    match field {
        Field::Signal => {
            let binding = signal_binding.ok_or(CanonicalError("signal binding required"))?;
            push_field(&mut out, binding)?;
        }
        Field::Param | Field::Value => {
            if signal_binding.is_some() {
                return Err(CanonicalError("signal binding requires signal field"));
            }
            push_field(&mut out, promise_id.as_bytes())?;
        }
    }
    push_field(&mut out, field.as_str().as_bytes())?;
    Ok(out)
}

/// Derive the synthetic nonce for one protected signal payload.
pub fn derive_signal_nonce(
    alias: &KeyAlias,
    origin: &str,
    signal_binding: &[u8],
    plaintext: &[u8],
    fingerprint_key: &FingerprintKey,
) -> [u8; NONCE_LEN] {
    let aad = make_aad(
        alias.as_str(),
        ENVELOPE_VERSION,
        ENVELOPE_ALGORITHM,
        origin,
        "",
        Field::Signal,
        Some(signal_binding),
    )
    .expect("signal AAD lengths fit u32");
    let mut message = Vec::new();
    message.extend_from_slice(b"DNS1");
    message.extend_from_slice(&1_u32.to_be_bytes());
    let _ = push_field(&mut message, &aad);
    let _ = push_field(&mut message, plaintext);
    let key = hmac::Key::new(hmac::HMAC_SHA256, fingerprint_key.as_bytes());
    let tag = hmac::sign(&key, &message);
    let mut nonce = [0_u8; NONCE_LEN];
    nonce.copy_from_slice(&tag.as_ref()[..NONCE_LEN]);
    nonce
}

/// Compute the keyed fingerprint for a logical argument value.
pub fn fingerprint_value(
    arguments: &JsonValue,
    alias: &KeyAlias,
    origin: &str,
    fingerprint_key: &FingerprintKey,
) -> Result<String> {
    let canonical = canonical_encode(arguments).map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_plaintext",
            Some(alias.as_str()),
            origin,
            None,
            None,
        )
    })?;
    let mut message = Vec::new();
    message.extend_from_slice(b"DNF1");
    message.extend_from_slice(&1_u32.to_be_bytes());
    for bytes in [alias.as_str().as_bytes(), origin.as_bytes(), &canonical] {
        push_field(&mut message, bytes).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_plaintext",
                Some(alias.as_str()),
                origin,
                None,
                None,
            )
        })?;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, fingerprint_key.as_bytes());
    let mac = hmac::sign(&key, &message);
    Ok(format!(
        "v1.{}.{}",
        alias,
        URL_SAFE_NO_PAD.encode(mac.as_ref())
    ))
}

fn split_fingerprint(value: &str, origin: &str) -> Result<(KeyAlias, Vec<u8>)> {
    let invalid = || {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_fingerprint",
            None,
            origin,
            None,
            None,
        )
    };
    let rest = value.strip_prefix(FINGERPRINT_PREFIX).ok_or_else(invalid)?;
    let separator = rest.rfind('.').ok_or_else(invalid)?;
    if separator == 0 {
        return Err(invalid());
    }
    let alias_text = &rest[..separator];
    let alias = KeyAlias::parse(alias_text).map_err(|_| invalid())?;
    let mac_text = &rest[separator + 1..];
    let mac = decode_base64url(mac_text).map_err(|_| invalid())?;
    if mac.len() != 32 {
        return Err(invalid());
    }
    Ok((alias, mac))
}

fn parse_fingerprint(
    value: &str,
    origin: &str,
    keyring: &BTreeMap<KeyAlias, KeyEntry>,
) -> Result<(KeyAlias, Vec<u8>)> {
    let (alias, mac) = split_fingerprint(value, origin)?;
    if !keyring.contains_key(&alias) {
        return Err(protection_error(
            ProtectionErrorKind::KeyNotFound,
            "key_not_found",
            Some(alias.as_str()),
            origin,
            None,
            None,
        ));
    }
    Ok((alias, mac))
}

pub fn verify_fingerprint(
    value: &str,
    arguments: &JsonValue,
    origin: &str,
    keyring: &BTreeMap<KeyAlias, KeyEntry>,
) -> Result<bool> {
    let (alias, expected) = parse_fingerprint(value, origin, keyring)?;
    let entry = keyring.get(&alias).ok_or_else(|| {
        protection_error(
            ProtectionErrorKind::KeyNotFound,
            "key_not_found",
            Some(alias.as_str()),
            origin,
            None,
            None,
        )
    })?;
    let actual = fingerprint_value(arguments, &alias, origin, entry.fingerprint_key())?;
    let (_, actual_mac) = parse_fingerprint(&actual, origin, keyring)?;
    Ok(constant_time_eq(&expected, &actual_mac))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left, right) in left.iter().zip(right) {
        difference |= left ^ right;
    }
    difference == 0
}

fn validate_tag_value(name: &str, value: &str) -> bool {
    let no_controls = || !value.is_empty() && !value.bytes().any(|byte| byte < 0x20);
    match name {
        "workflow:invoke" | "workflow:fn" | "workflow:origin" | "workflow:parent"
        | "workflow:run" | "workflow:branch" | "workflow:prefix" | "workflow:schedule"
        | "workflow:version" => no_controls(),
        "workflow:target" => {
            no_controls() && !value.contains('@') && !value.contains('?') && !value.contains('#')
        }
        "workflow:fn-version" => {
            !value.is_empty()
                && value.len() <= 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }
        "workflow:timer" | "workflow:external" => value == "true",
        "workflow:delay" => !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
        "workflow:scope" => matches!(value, "local" | "global"),
        "workflow:marker" => value == "inflight",
        _ => false,
    }
}

pub fn validate_tags(
    tags: &HashMap<String, String>,
    origin: &str,
    keyring: &BTreeMap<KeyAlias, KeyEntry>,
) -> Result<()> {
    for (name, value) in tags {
        if !ALLOWED_TAGS.contains(&name.as_str()) {
            return Err(forbidden_metadata(origin, Field::Param, ""));
        }
        if name == "workflow:args" {
            parse_fingerprint(value, origin, keyring)?;
            continue;
        }
        if !validate_tag_value(name, value) {
            return Err(forbidden_metadata(origin, Field::Param, ""));
        }
    }
    Ok(())
}

fn decode_base64url(value: &str) -> std::result::Result<Vec<u8>, ()> {
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(());
    }
    let decoded = URL_SAFE_NO_PAD.decode(value).map_err(|_| ())?;
    if URL_SAFE_NO_PAD.encode(&decoded) != value {
        return Err(());
    }
    Ok(decoded)
}

fn envelope_field_bytes(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn parse_envelope(
    data: &str,
    alias: &str,
    origin: &str,
    field: Field,
    promise_id: &str,
) -> Result<Envelope> {
    let raw = decode_base64url(data).map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_envelope_encoding",
            Some(alias),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let text = String::from_utf8(raw).map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "malformed_envelope",
            Some(alias),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let malformed = || {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "malformed_envelope",
            Some(alias),
            origin,
            Some(field),
            Some(promise_id),
        )
    };
    let envelope: Envelope = serde_json::from_str(&text).map_err(|_| malformed())?;
    if envelope.v > MAX_SAFE_INTEGER
        || envelope.alg.is_empty()
        || !envelope
            .alg
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || !envelope_field_bytes(&envelope.nonce)
        || !envelope_field_bytes(&envelope.ciphertext)
        || !envelope_field_bytes(&envelope.tag)
    {
        return Err(malformed());
    }
    if serde_json::to_string(&envelope).map_err(|_| malformed())? != text {
        return Err(malformed());
    }
    Ok(envelope)
}

fn validated_headers(
    value: &JsonValue,
    origin: &str,
    field: Field,
    promise_id: &str,
) -> Result<(Option<KeyAlias>, Option<String>, Option<String>)> {
    let object = value.as_object().ok_or_else(|| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_value",
            None,
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let headers_value = object.get("headers");
    let empty = Map::new();
    let headers = match headers_value {
        None | Some(JsonValue::Null) => &empty,
        Some(JsonValue::Object(headers)) => headers,
        Some(_) => {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_headers",
                None,
                origin,
                Some(field),
                Some(promise_id),
            ))
        }
    };
    let mut normalized = HashMap::new();
    for (name, value) in headers {
        let Some(value) = value.as_str() else {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_headers",
                None,
                origin,
                Some(field),
                Some(promise_id),
            ));
        };
        normalized.insert(name.clone(), value.to_owned());
    }
    let alias = match normalized.get(KEY_ALIAS_HEADER) {
        Some(alias) => Some(KeyAlias::parse(alias).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_key_alias",
                None,
                origin,
                Some(field),
                Some(promise_id),
            )
        })?),
        None => None,
    };
    let mut error_kind = None;
    for (name, value) in &normalized {
        if name == KEY_ALIAS_HEADER {
            continue;
        }
        if name == ERROR_HEADER {
            if !ERROR_KINDS.contains(&value.as_str()) {
                return Err(forbidden_metadata(origin, field, promise_id));
            }
            error_kind = Some(value.clone());
            continue;
        }
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "forbidden_clear_metadata",
            alias.as_ref().map(KeyAlias::as_str),
            origin,
            Some(field),
            Some(promise_id),
        ));
    }
    Ok((
        alias,
        error_kind,
        object
            .get("data")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
    ))
}

pub fn open_protected_value(
    value: &JsonValue,
    origin: &str,
    keyring: &BTreeMap<KeyAlias, KeyEntry>,
    promise_id: &str,
    field: Field,
    outcome: Option<Outcome>,
    signal: Option<&SignalIdentity>,
) -> Result<OpenedValue> {
    let context_id = signal
        .map(SignalIdentity::error_id)
        .unwrap_or_else(|| promise_id.to_owned());
    let context_id = context_id.as_str();
    let (alias, error_kind, data) = validated_headers(value, origin, field, context_id)?;
    let Some(alias) = alias else {
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "missing_key_alias",
            None,
            origin,
            Some(field),
            Some(context_id),
        ));
    };
    let Some(data) = data.filter(|data| !data.is_empty()) else {
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "missing_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(context_id),
        ));
    };
    match field {
        Field::Signal if signal.is_none() => {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_field",
                Some(alias.as_str()),
                origin,
                Some(field),
                Some(context_id),
            ))
        }
        Field::Param | Field::Value if signal.is_some() => {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_field",
                Some(alias.as_str()),
                origin,
                Some(field),
                Some(context_id),
            ))
        }
        _ => {}
    }
    if field == Field::Param && error_kind.is_some() {
        return Err(forbidden_metadata(origin, field, context_id));
    }
    if outcome == Some(Outcome::Resolved) && error_kind.is_some() {
        return Err(forbidden_metadata(origin, field, context_id));
    }
    if outcome == Some(Outcome::Rejected) && error_kind.is_none() {
        return Err(forbidden_metadata(origin, field, context_id));
    }
    let envelope = parse_envelope(&data, alias.as_str(), origin, field, context_id)?;
    if envelope.v != ENVELOPE_VERSION {
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "unsupported_version",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(context_id),
        ));
    }
    if envelope.alg != ENVELOPE_ALGORITHM {
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "unsupported_algorithm",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(context_id),
        ));
    }
    let entry = keyring.get(&alias).ok_or_else(|| {
        protection_error(
            ProtectionErrorKind::KeyNotFound,
            "key_not_found",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(context_id),
        )
    })?;
    let decode_part = |value: &str, reason: &str| {
        decode_base64url(value).map_err(|_| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                reason,
                Some(alias.as_str()),
                origin,
                Some(field),
                Some(context_id),
            )
        })
    };
    let nonce = decode_part(&envelope.nonce, "invalid_nonce")?;
    let ciphertext = decode_part(&envelope.ciphertext, "invalid_ciphertext")?;
    let tag = decode_part(&envelope.tag, "invalid_tag")?;
    if nonce.len() != NONCE_LEN || tag.len() != TAG_LEN {
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(context_id),
        ));
    }
    let aad = make_aad(
        alias.as_str(),
        envelope.v,
        &envelope.alg,
        origin,
        promise_id,
        field,
        signal.map(SignalIdentity::binding).as_deref(),
    )
    .map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_field",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(context_id),
        )
    })?;
    let plaintext =
        aes_open(entry.encryption_key(), &nonce, &ciphertext, &tag, &aad).map_err(|_| {
            protection_error(
                ProtectionErrorKind::AuthenticationFailed,
                "authentication_failed",
                Some(alias.as_str()),
                origin,
                Some(field),
                Some(context_id),
            )
        })?;
    Ok(OpenedValue {
        alias,
        envelope,
        plaintext,
        aad,
    })
}

fn aes_open(
    key_bytes: &EncryptionKey,
    nonce: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
    aad: &[u8],
) -> std::result::Result<Vec<u8>, ()> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes.as_bytes()).map_err(|_| ())?;
    let key = LessSafeKey::new(unbound);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| ())?;
    let mut in_out = Vec::with_capacity(ciphertext.len() + tag.len());
    in_out.extend_from_slice(ciphertext);
    in_out.extend_from_slice(tag);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut in_out,
        )
        .map_err(|_| ())?;
    Ok(plaintext.to_vec())
}

#[allow(clippy::too_many_arguments)]
pub fn seal_protected_value(
    plaintext: &[u8],
    origin: &str,
    promise_id: &str,
    field: Field,
    alias: &KeyAlias,
    encryption_key: &EncryptionKey,
    nonce: &[u8],
    extra_headers: Option<&HashMap<String, String>>,
    signal: Option<&SignalIdentity>,
) -> Result<SealedValue> {
    if nonce.len() != NONCE_LEN {
        return Err(protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(promise_id),
        ));
    }
    match field {
        Field::Signal if signal.is_none() => {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_field",
                Some(alias.as_str()),
                origin,
                Some(field),
                Some(promise_id),
            ))
        }
        Field::Param | Field::Value if signal.is_some() => {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_field",
                Some(alias.as_str()),
                origin,
                Some(field),
                Some(promise_id),
            ))
        }
        _ => {}
    }
    let aad = make_aad(
        alias.as_str(),
        ENVELOPE_VERSION,
        ENVELOPE_ALGORITHM,
        origin,
        promise_id,
        field,
        signal.map(SignalIdentity::binding).as_deref(),
    )
    .map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_field",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let unbound = UnboundKey::new(&AES_256_GCM, encryption_key.as_bytes()).map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let key = LessSafeKey::new(unbound);
    let nonce_array: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_array),
        Aad::from(&aad),
        &mut in_out,
    )
    .map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "invalid_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    let tag = in_out.split_off(in_out.len().saturating_sub(TAG_LEN));
    let envelope = Envelope {
        v: ENVELOPE_VERSION,
        alg: ENVELOPE_ALGORITHM.to_owned(),
        nonce: URL_SAFE_NO_PAD.encode(nonce),
        ciphertext: URL_SAFE_NO_PAD.encode(&in_out),
        tag: URL_SAFE_NO_PAD.encode(&tag),
    };
    let mut headers = HashMap::new();
    headers.insert(KEY_ALIAS_HEADER.to_owned(), alias.to_string());
    if let Some(extra) = extra_headers {
        for (name, value) in extra {
            if name == KEY_ALIAS_HEADER {
                if value != alias.as_str() {
                    return Err(forbidden_metadata(origin, field, promise_id));
                }
                continue;
            }
            if name == ERROR_HEADER {
                if field == Field::Param || !ERROR_KINDS.contains(&value.as_str()) {
                    return Err(forbidden_metadata(origin, field, promise_id));
                }
                continue;
            }
            return Err(forbidden_metadata(origin, field, promise_id));
        }
        headers.extend(extra.clone());
    }
    let envelope_bytes = serde_json::to_vec(&envelope).map_err(|_| {
        protection_error(
            ProtectionErrorKind::UnsupportedEnvelope,
            "malformed_envelope",
            Some(alias.as_str()),
            origin,
            Some(field),
            Some(promise_id),
        )
    })?;
    Ok(SealedValue {
        value: Value {
            headers: Some(headers),
            data: Some(URL_SAFE_NO_PAD.encode(envelope_bytes)),
        },
        envelope,
        aad,
    })
}

/// Strict canonical binary encoding of a JSON-compatible value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanonicalError(pub &'static str);

impl std::fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CanonicalError {}

fn validate_float(value: f64) -> std::result::Result<f64, CanonicalError> {
    if !value.is_finite() {
        return Err(CanonicalError("non-finite number"));
    }
    if value == 0.0 {
        return Ok(0.0);
    }
    if value.fract() == 0.0 && value.abs() > MAX_SAFE_INTEGER as f64 {
        return Err(CanonicalError("unsafe integer"));
    }
    Ok(value)
}

fn number_to_f64(number: &serde_json::Number) -> std::result::Result<f64, CanonicalError> {
    if let Some(value) = number.as_u64() {
        if value > MAX_SAFE_INTEGER {
            return Err(CanonicalError("unsafe integer"));
        }
        return Ok(value as f64);
    }
    if let Some(value) = number.as_i64() {
        if value.unsigned_abs() > MAX_SAFE_INTEGER {
            return Err(CanonicalError("unsafe integer"));
        }
        return Ok(value as f64);
    }
    validate_float(number.as_f64().ok_or(CanonicalError("invalid number"))?)
}

fn canonical_encode_into(
    value: &JsonValue,
    out: &mut Vec<u8>,
    depth: usize,
) -> std::result::Result<(), CanonicalError> {
    if depth > MAX_CANONICAL_DEPTH {
        return Err(CanonicalError("value exceeds maximum nesting depth"));
    }
    match value {
        JsonValue::Null => out.push(0x00),
        JsonValue::Bool(false) => out.push(0x01),
        JsonValue::Bool(true) => out.push(0x02),
        JsonValue::Number(number) => {
            out.push(0x03);
            let number = number_to_f64(number)?;
            out.extend_from_slice(&number.to_bits().to_be_bytes());
        }
        JsonValue::String(string) => {
            out.push(0x04);
            push_field(out, string.as_bytes())?;
        }
        JsonValue::Array(values) => {
            out.push(0x05);
            out.extend_from_slice(&u32_bytes(values.len())?);
            for value in values {
                canonical_encode_into(value, out, depth + 1)?;
            }
        }
        JsonValue::Object(map) => {
            let mut entries: Vec<(&[u8], &JsonValue)> = map
                .iter()
                .map(|(key, value)| (key.as_bytes(), value))
                .collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            for pair in entries.windows(2) {
                if pair[0].0 == pair[1].0 {
                    return Err(CanonicalError("duplicate object key"));
                }
            }
            out.push(0x06);
            out.extend_from_slice(&u32_bytes(entries.len())?);
            for (key, value) in entries {
                push_field(out, key)?;
                canonical_encode_into(value, out, depth + 1)?;
            }
        }
    }
    Ok(())
}

pub fn canonical_encode(value: &JsonValue) -> std::result::Result<Vec<u8>, CanonicalError> {
    let mut out = Vec::new();
    canonical_encode_into(value, &mut out, 0)?;
    Ok(out)
}

struct CanonicalReader<'a> {
    raw: &'a [u8],
    offset: usize,
    depth: usize,
}

impl<'a> CanonicalReader<'a> {
    fn take(&mut self, length: usize) -> std::result::Result<&'a [u8], CanonicalError> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or(CanonicalError("truncated canonical value"))?;
        if end > self.raw.len() {
            return Err(CanonicalError("truncated canonical value"));
        }
        let result = &self.raw[self.offset..end];
        self.offset = end;
        Ok(result)
    }

    fn byte(&mut self) -> std::result::Result<u8, CanonicalError> {
        Ok(self.take(1)?[0])
    }

    fn length(&mut self) -> std::result::Result<usize, CanonicalError> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| CanonicalError("truncated canonical value"))?;
        Ok(u32::from_be_bytes(bytes) as usize)
    }

    fn field(&mut self) -> std::result::Result<&'a [u8], CanonicalError> {
        let length = self.length()?;
        self.take(length)
    }

    fn string(&mut self) -> std::result::Result<String, CanonicalError> {
        let bytes = self.field()?;
        String::from_utf8(bytes.to_vec()).map_err(|_| CanonicalError("invalid utf-8"))
    }

    fn value(&mut self) -> std::result::Result<JsonValue, CanonicalError> {
        if self.depth > MAX_CANONICAL_DEPTH {
            return Err(CanonicalError("value exceeds maximum nesting depth"));
        }
        match self.byte()? {
            0x00 => Ok(JsonValue::Null),
            0x01 => Ok(JsonValue::Bool(false)),
            0x02 => Ok(JsonValue::Bool(true)),
            0x03 => {
                let bits: [u8; 8] = self
                    .take(8)?
                    .try_into()
                    .map_err(|_| CanonicalError("truncated canonical value"))?;
                let value = f64::from_bits(u64::from_be_bytes(bits));
                if !value.is_finite() {
                    return Err(CanonicalError("non-finite number"));
                }
                if value == 0.0 {
                    if bits[0] & 0x80 != 0 {
                        return Err(CanonicalError("non-canonical negative zero"));
                    }
                    return Ok(JsonValue::Number(0.into()));
                }
                if value.fract() == 0.0 {
                    if value.abs() > MAX_SAFE_INTEGER as f64 {
                        return Err(CanonicalError("unsafe integer"));
                    }
                    return Ok(JsonValue::Number((value as i64).into()));
                }
                let number =
                    serde_json::Number::from_f64(value).ok_or(CanonicalError("invalid number"))?;
                Ok(JsonValue::Number(number))
            }
            0x04 => Ok(JsonValue::String(self.string()?)),
            0x05 => {
                let count = self.length()?;
                let mut values = Vec::with_capacity(count.min(self.raw.len()));
                self.depth += 1;
                for _ in 0..count {
                    values.push(self.value()?);
                }
                self.depth -= 1;
                Ok(JsonValue::Array(values))
            }
            0x06 => {
                let count = self.length()?;
                let mut map = Map::new();
                let mut previous: Option<&[u8]> = None;
                for _ in 0..count {
                    let key_raw = self.field()?;
                    if previous.is_some_and(|previous| previous >= key_raw) {
                        return Err(CanonicalError("non-canonical object key order"));
                    }
                    previous = Some(key_raw);
                    let key = String::from_utf8(key_raw.to_vec())
                        .map_err(|_| CanonicalError("invalid utf-8"))?;
                    if map.contains_key(&key) {
                        return Err(CanonicalError("duplicate object key"));
                    }
                    self.depth += 1;
                    let value = self.value()?;
                    self.depth -= 1;
                    map.insert(key, value);
                }
                Ok(JsonValue::Object(map))
            }
            _ => Err(CanonicalError("unknown canonical value tag")),
        }
    }
}

pub fn canonical_decode(raw: &[u8]) -> std::result::Result<JsonValue, CanonicalError> {
    let mut reader = CanonicalReader {
        raw,
        offset: 0,
        depth: 0,
    };
    let value = reader.value()?;
    if reader.offset != raw.len() {
        return Err(CanonicalError("trailing canonical data"));
    }
    Ok(value)
}

fn clear_value_to_json(value: &Value) -> std::result::Result<JsonValue, ()> {
    if value
        .headers
        .as_ref()
        .is_some_and(|headers| !headers.is_empty())
    {
        return Err(());
    }
    let data = value.data.as_deref().ok_or(())?;
    if data.is_empty() {
        return Ok(JsonValue::Null);
    }
    crate::codec::decode::<JsonValue>(value)
        .map_err(|_| ())?
        .ok_or(())
}

fn failure_message(value: &JsonValue) -> String {
    match value {
        JsonValue::Object(map) => match (
            map.get("name").and_then(JsonValue::as_str),
            map.get("message").and_then(JsonValue::as_str),
        ) {
            (Some(name), Some(message)) => format!("{name}: {message}"),
            _ => map
                .get("message")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    serde_json::to_string(value).unwrap_or_else(|_| "rejected".to_owned())
                }),
        },
        JsonValue::String(message) => message.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "rejected".to_owned()),
    }
}

fn has_failure_shape(value: &JsonValue) -> bool {
    value.as_object().is_some_and(|map| {
        map.get("name").is_some_and(JsonValue::is_string)
            && map.get("message").is_some_and(JsonValue::is_string)
    })
}

fn strip_failure_stacks(value: &mut JsonValue) {
    let JsonValue::Object(map) = value else {
        return;
    };
    map.remove("stack");
    if let Some(cause) = map.get_mut("cause") {
        strip_failure_stacks(cause);
    }
}

fn failure_object(failure: &JsonValue, failure_stacks: bool) -> JsonValue {
    match failure {
        JsonValue::Object(map) => {
            let has_name = map.get("name").is_some_and(JsonValue::is_string);
            let has_message = map.get("message").is_some_and(JsonValue::is_string);
            if has_name && has_message {
                let mut result = failure.clone();
                if !failure_stacks {
                    strip_failure_stacks(&mut result);
                }
                return result;
            }
            let mut result = Map::new();
            result.insert(
                "name".to_owned(),
                map.get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Error")
                    .to_owned()
                    .into(),
            );
            result.insert(
                "message".to_owned(),
                map.get("message")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        serde_json::to_string(failure).unwrap_or_else(|_| "failure".to_owned())
                    })
                    .into(),
            );
            result.insert("detail".to_owned(), failure.clone());
            JsonValue::Object(result)
        }
        JsonValue::String(message) => serde_json::json!({"name": "Error", "message": message}),
        JsonValue::Null => serde_json::json!({"name": "NoneType", "message": "None"}),
        other => serde_json::json!({
            "name": "Error",
            "message": serde_json::to_string(other).unwrap_or_else(|_| "failure".to_owned()),
            "detail": other,
        }),
    }
}

fn failure_from_clear_value(value: &Value) -> JsonValue {
    let Some(data) = value.data.as_deref().filter(|data| !data.is_empty()) else {
        return JsonValue::Null;
    };
    match crate::codec::decode::<JsonValue>(value) {
        Ok(Some(logical)) => logical,
        _ => serde_json::from_str(data).unwrap_or_else(|_| JsonValue::String(data.to_owned())),
    }
}

pub fn redact_value(value: &Value, field: Option<Field>) -> JsonValue {
    let generic = serde_json::json!({"redacted": true, "reason": "protected"});
    let Some(headers) = value.headers.as_ref() else {
        return generic;
    };
    let Some(alias) = headers.get(KEY_ALIAS_HEADER) else {
        return generic;
    };
    if KeyAlias::parse(alias).is_err() {
        return generic;
    }
    let Some(data) = value.data.as_deref() else {
        return generic;
    };
    let field_name = field.map(Field::as_str).unwrap_or("value");
    match parse_envelope(data, alias, "", Field::Value, "") {
        Ok(envelope) => serde_json::json!({
            "redacted": true,
            "keyAlias": alias,
            "envelopeVersion": envelope.v,
            "algorithm": envelope.alg,
            "field": field_name,
            "encodedBytes": data.len(),
        }),
        Err(_) => generic,
    }
}

/// Build a restore receipt from `(field, Value)` entries.
pub fn restore_receipt(origin: &str, entries: &[(Field, &Value)]) -> Result<JsonValue> {
    restore_receipt_with_tags(origin, entries, &[])
}

/// Build a restore receipt from Value entries and retained promise tags.
///
/// Aliases referenced only by a retained `workflow:args` fingerprint are
/// listed with the `fingerprint` purpose and no envelope versions or
/// algorithms, unless a Value envelope uses the same alias.
type AliasRequirements = (BTreeSet<u64>, BTreeSet<String>, BTreeSet<String>);

pub fn restore_receipt_with_tags(
    origin: &str,
    entries: &[(Field, &Value)],
    tag_sets: &[&HashMap<String, String>],
) -> Result<JsonValue> {
    let mut aliases: BTreeMap<String, AliasRequirements> = BTreeMap::new();
    let mut fields = BTreeSet::new();
    for (field, value) in entries {
        if !field.is_promise() {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "invalid_field",
                None,
                origin,
                Some(*field),
                None,
            ));
        }
        let headers = value.headers.as_ref();
        let alias = headers
            .and_then(|headers| headers.get(KEY_ALIAS_HEADER))
            .ok_or_else(|| {
                protection_error(
                    ProtectionErrorKind::UnsupportedEnvelope,
                    "missing_key_alias",
                    None,
                    origin,
                    Some(*field),
                    None,
                )
            })?;
        if KeyAlias::parse(alias).is_err() {
            return Err(protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "missing_key_alias",
                None,
                origin,
                Some(*field),
                None,
            ));
        }
        let data = value.data.as_deref().ok_or_else(|| {
            protection_error(
                ProtectionErrorKind::UnsupportedEnvelope,
                "missing_key_alias",
                None,
                origin,
                Some(*field),
                None,
            )
        })?;
        let envelope = parse_envelope(data, alias, origin, *field, "")?;
        let bucket = aliases
            .entry(alias.clone())
            .or_insert_with(|| (BTreeSet::new(), BTreeSet::new(), BTreeSet::new()));
        bucket.0.insert(envelope.v);
        bucket.1.insert(envelope.alg);
        bucket.2.insert("decrypt".to_owned());
        bucket.2.insert("fingerprint".to_owned());
        fields.insert(field.as_str().to_owned());
    }
    for tags in tag_sets {
        let Some(fingerprint) = tags.get("workflow:args") else {
            continue;
        };
        let (alias, _) = split_fingerprint(fingerprint, origin)?;
        let bucket = aliases
            .entry(alias.to_string())
            .or_insert_with(|| (BTreeSet::new(), BTreeSet::new(), BTreeSet::new()));
        bucket.2.insert("fingerprint".to_owned());
    }
    let required: Vec<JsonValue> = aliases
        .into_iter()
        .map(|(alias, (versions, algorithms, purposes))| {
            serde_json::json!({
                "alias": alias,
                "purposes": purposes.into_iter().collect::<Vec<_>>(),
                "envelopeVersions": versions.into_iter().collect::<Vec<_>>(),
                "algorithms": algorithms.into_iter().collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(serde_json::json!({
        "format": "durable-nats-protection-restore/v1",
        "origin": origin,
        "requiredKeys": required,
        "fields": fields.into_iter().collect::<Vec<_>>(),
        "oldKeysReadOnly": true,
    }))
}
