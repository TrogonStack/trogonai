use std::fmt;
use std::str::FromStr;

use buffa::EnumValue;
use trogonai_key_custody_proto::key_custody::v1alpha1::KeyRef as WireKeyRef;
use trogonai_key_custody_proto::sealing::v1 as wire;

use crate::constants::{MAX_TEXT_LEN, SECRET_LEN};

macro_rules! secret_bytes {
    ($(#[$meta:meta])* $name:ident, $error:ident) => {
        $(#[$meta])*
        pub struct $name(zeroize::Zeroizing<[u8; SECRET_LEN]>);

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $error {
            pub len: usize,
        }

        impl fmt::Display for $error {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(
                    f,
                    "{} must be {} bytes, got {}",
                    stringify!($name),
                    SECRET_LEN,
                    self.len
                )
            }
        }

        impl std::error::Error for $error {}

        impl $name {
            pub fn new(bytes: [u8; SECRET_LEN]) -> Self {
                Self(zeroize::Zeroizing::new(bytes))
            }

            pub fn from_zeroizing(bytes: zeroize::Zeroizing<[u8; SECRET_LEN]>) -> Self {
                Self(bytes)
            }

            pub fn try_from_slice(bytes: &[u8]) -> Result<Self, $error> {
                if bytes.len() != SECRET_LEN {
                    return Err($error { len: bytes.len() });
                }
                let mut inner = zeroize::Zeroizing::new([0u8; SECRET_LEN]);
                inner.copy_from_slice(bytes);
                Ok(Self(inner))
            }

            pub fn expose_secret(&self) -> &[u8; SECRET_LEN] {
                &self.0
            }
        }

        impl Clone for $name {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}(<redacted>)", stringify!($name))
            }
        }
    };
}

macro_rules! text_value_object {
    ($(#[$meta:meta])* $name:ident, $error:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $error {
            Empty,
            TooLong { len: usize },
        }

        impl fmt::Display for $error {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    Self::Empty => write!(f, "{} must not be empty", stringify!($name)),
                    Self::TooLong { len } => write!(
                        f,
                        "{} is {len} bytes, above the {} byte limit",
                        stringify!($name),
                        MAX_TEXT_LEN
                    ),
                }
            }
        }

        impl std::error::Error for $error {}

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, $error> {
                let value = value.into();
                if value.is_empty() {
                    return Err($error::Empty);
                }
                if value.len() > MAX_TEXT_LEN {
                    return Err($error::TooLong { len: value.len() });
                }
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TenantId(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TenantIdError {
    #[error("account public key must be 56 characters, got {len}")]
    InvalidLength { len: usize },
    #[error("account public key must start with 'A'")]
    NotAnAccountKey,
    #[error("account public key contains '{0}' outside the base32 alphabet")]
    InvalidCharacter(char),
}

impl TenantId {
    pub fn new(value: impl Into<String>) -> Result<Self, TenantIdError> {
        let value = value.into();
        let len = value.chars().count();
        if len != 56 {
            return Err(TenantIdError::InvalidLength { len });
        }
        if !value.starts_with('A') {
            return Err(TenantIdError::NotAnAccountKey);
        }
        if let Some(c) = value.chars().find(|c| !matches!(c, 'A'..='Z' | '2'..='7')) {
            return Err(TenantIdError::InvalidCharacter(c));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for TenantId {
    type Err = TenantIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BucketName(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BucketNameError {
    #[error("bucket name must not be empty")]
    Empty,
    #[error("bucket name contains invalid character '{0}'")]
    InvalidCharacter(char),
}

impl BucketName {
    pub fn new(value: impl Into<String>) -> Result<Self, BucketNameError> {
        let value = value.into();
        if value.is_empty() {
            return Err(BucketNameError::Empty);
        }
        if let Some(c) = value
            .chars()
            .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
        {
            return Err(BucketNameError::InvalidCharacter(c));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BucketName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StreamName(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamNameError {
    #[error("stream name must not be empty")]
    Empty,
    #[error("stream name contains invalid character '{0}'")]
    InvalidCharacter(char),
}

impl StreamName {
    pub fn new(value: impl Into<String>) -> Result<Self, StreamNameError> {
        let value = value.into();
        if value.is_empty() {
            return Err(StreamNameError::Empty);
        }
        if let Some(c) = value
            .chars()
            .find(|c| c.is_whitespace() || c.is_control() || matches!(c, '.' | '*' | '>' | '/' | '\\'))
        {
            return Err(StreamNameError::InvalidCharacter(c));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KvStoreName(BucketName);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KvStoreNameError {
    #[error("store name must start with KV_")]
    MissingPrefix,
    #[error("invalid bucket in store name: {0}")]
    Bucket(#[source] BucketNameError),
}

impl KvStoreName {
    pub fn new(bucket: BucketName) -> Self {
        Self(bucket)
    }

    pub fn bucket(&self) -> &BucketName {
        &self.0
    }
}

impl FromStr for KvStoreName {
    type Err = KvStoreNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bucket = s.strip_prefix("KV_").ok_or(KvStoreNameError::MissingPrefix)?;
        BucketName::new(bucket).map(Self).map_err(KvStoreNameError::Bucket)
    }
}

impl fmt::Display for KvStoreName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KV_{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectStoreName(BucketName);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ObjectStoreNameError {
    #[error("store name must start with OBJ_")]
    MissingPrefix,
    #[error("invalid bucket in store name: {0}")]
    Bucket(#[source] BucketNameError),
}

impl ObjectStoreName {
    pub fn new(bucket: BucketName) -> Self {
        Self(bucket)
    }

    pub fn bucket(&self) -> &BucketName {
        &self.0
    }
}

impl FromStr for ObjectStoreName {
    type Err = ObjectStoreNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bucket = s.strip_prefix("OBJ_").ok_or(ObjectStoreNameError::MissingPrefix)?;
        BucketName::new(bucket).map(Self).map_err(ObjectStoreNameError::Bucket)
    }
}

impl fmt::Display for ObjectStoreName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OBJ_{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StoreName {
    Stream(StreamName),
    Kv(KvStoreName),
    Object(ObjectStoreName),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StoreNameError {
    #[error("invalid stream store: {0}")]
    Stream(#[source] StreamNameError),
    #[error("invalid KV store: {0}")]
    Kv(#[source] KvStoreNameError),
    #[error("invalid object store: {0}")]
    Object(#[source] ObjectStoreNameError),
}

impl FromStr for StoreName {
    type Err = StoreNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.starts_with("KV_") {
            s.parse().map(Self::Kv).map_err(StoreNameError::Kv)
        } else if s.starts_with("OBJ_") {
            s.parse().map(Self::Object).map_err(StoreNameError::Object)
        } else {
            StreamName::new(s).map(Self::Stream).map_err(StoreNameError::Stream)
        }
    }
}

impl fmt::Display for StoreName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stream(name) => name.fmt(f),
            Self::Kv(name) => name.fmt(f),
            Self::Object(name) => name.fmt(f),
        }
    }
}

impl From<StreamName> for StoreName {
    fn from(name: StreamName) -> Self {
        Self::Stream(name)
    }
}

impl From<KvStoreName> for StoreName {
    fn from(name: KvStoreName) -> Self {
        Self::Kv(name)
    }
}

impl From<ObjectStoreName> for StoreName {
    fn from(name: ObjectStoreName) -> Self {
        Self::Object(name)
    }
}

text_value_object!(
    /// A KV key after any version prefix.
    KvKey,
    KvKeyError
);
text_value_object!(
    /// The Trogon-Event-Type header of an event.
    EventType,
    EventTypeError
);
text_value_object!(
    /// The Nats-Msg-Id header of a message.
    NatsMessageId,
    NatsMessageIdError
);
text_value_object!(
    /// The subject a record is stored under.
    StoredSubject,
    StoredSubjectError
);
text_value_object!(
    /// The name of an object inside an object store.
    ObjectName,
    ObjectNameError
);
text_value_object!(
    /// The fully qualified protobuf name of the message a sealed value carries.
    MessageFullName,
    MessageFullNameError
);
text_value_object!(
    /// The opaque key reference of the key-encryption key that wrapped a share.
    KekRef,
    KekRefError
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Generation(std::num::NonZeroU32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("generation must be greater than 0")]
pub struct GenerationError;

impl Generation {
    pub fn new(value: u32) -> Result<Self, GenerationError> {
        std::num::NonZeroU32::new(value).map(Self).ok_or(GenerationError)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

impl TryFrom<u32> for Generation {
    type Error = GenerationError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for Generation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesId {
    tenant: TenantId,
    store: StoreName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SeriesIdError {
    #[error("series id must be <tenant>.<store>")]
    MissingSeparator,
    #[error("invalid tenant in series id: {0}")]
    Tenant(#[source] TenantIdError),
    #[error("invalid store in series id: {0}")]
    Store(#[source] StoreNameError),
}

impl SeriesId {
    pub fn new(tenant: TenantId, store: StoreName) -> Self {
        Self { tenant, store }
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn store(&self) -> &StoreName {
        &self.store
    }
}

impl FromStr for SeriesId {
    type Err = SeriesIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (tenant, store) = s.split_once('.').ok_or(SeriesIdError::MissingSeparator)?;
        Ok(Self {
            tenant: tenant.parse().map_err(SeriesIdError::Tenant)?,
            store: store.parse().map_err(SeriesIdError::Store)?,
        })
    }
}

impl fmt::Display for SeriesId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.tenant, self.store)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SealingAlgorithm {
    Aes256GcmHkdfSha256,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SealingAlgorithmError {
    #[error("sealing algorithm is unspecified")]
    Unspecified,
    #[error("sealing algorithm {0} is unknown")]
    Unknown(i32),
}

impl SealingAlgorithm {
    pub fn number(self) -> u32 {
        match self {
            Self::Aes256GcmHkdfSha256 => 1,
        }
    }

    pub fn to_wire(self) -> EnumValue<wire::SealingAlgorithm> {
        match self {
            Self::Aes256GcmHkdfSha256 => wire::SealingAlgorithm::Aes256GcmHkdfSha256.into(),
        }
    }
}

impl TryFrom<EnumValue<wire::SealingAlgorithm>> for SealingAlgorithm {
    type Error = SealingAlgorithmError;

    fn try_from(value: EnumValue<wire::SealingAlgorithm>) -> Result<Self, Self::Error> {
        match value {
            EnumValue::Known(wire::SealingAlgorithm::SEALING_ALGORITHM_AES256_GCM_HKDF_SHA256) => {
                Ok(Self::Aes256GcmHkdfSha256)
            }
            EnumValue::Known(wire::SealingAlgorithm::SEALING_ALGORITHM_UNSPECIFIED) => {
                Err(SealingAlgorithmError::Unspecified)
            }
            EnumValue::Unknown(number) => Err(SealingAlgorithmError::Unknown(number)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WrappingAlgorithm {
    EnvelopeWrappingV1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WrappingAlgorithmError {
    #[error("wrapping algorithm is unspecified")]
    Unspecified,
    #[error("wrapping algorithm {0} is unknown")]
    Unknown(i32),
}

impl WrappingAlgorithm {
    pub fn to_wire(self) -> EnumValue<wire::WrappingAlgorithm> {
        match self {
            Self::EnvelopeWrappingV1 => wire::WrappingAlgorithm::EnvelopeWrappingV1.into(),
        }
    }
}

impl TryFrom<EnumValue<wire::WrappingAlgorithm>> for WrappingAlgorithm {
    type Error = WrappingAlgorithmError;

    fn try_from(value: EnumValue<wire::WrappingAlgorithm>) -> Result<Self, Self::Error> {
        match value {
            EnumValue::Known(wire::WrappingAlgorithm::WRAPPING_ALGORITHM_ENVELOPE_WRAPPING_V1) => {
                Ok(Self::EnvelopeWrappingV1)
            }
            EnumValue::Known(wire::WrappingAlgorithm::WRAPPING_ALGORITHM_UNSPECIFIED) => {
                Err(WrappingAlgorithmError::Unspecified)
            }
            EnumValue::Unknown(number) => Err(WrappingAlgorithmError::Unknown(number)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AadLayout {
    StreamEvent,
    KvRecord,
    ClaimBlob,
    Object,
    TokenSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AadLayoutError {
    #[error("AAD layout is unspecified")]
    Unspecified,
    #[error("AAD layout {0} is unknown")]
    Unknown(i32),
}

impl AadLayout {
    pub fn label(self) -> &'static str {
        match self {
            Self::StreamEvent => "trogon/sealing/stream-event/v1",
            Self::KvRecord => "trogon/sealing/kv-record/v1",
            Self::ClaimBlob => "trogon/sealing/claim-blob/v1",
            Self::Object => "trogon/sealing/object/v1",
            Self::TokenSet => "trogon/sealing/token-set/v1",
        }
    }

    pub fn to_wire(self) -> EnumValue<wire::AadLayout> {
        match self {
            Self::StreamEvent => wire::AadLayout::StreamEvent,
            Self::KvRecord => wire::AadLayout::KvRecord,
            Self::ClaimBlob => wire::AadLayout::ClaimBlob,
            Self::Object => wire::AadLayout::Object,
            Self::TokenSet => wire::AadLayout::TokenSet,
        }
        .into()
    }
}

impl TryFrom<EnumValue<wire::AadLayout>> for AadLayout {
    type Error = AadLayoutError;

    fn try_from(value: EnumValue<wire::AadLayout>) -> Result<Self, Self::Error> {
        match value {
            EnumValue::Known(wire::AadLayout::AAD_LAYOUT_STREAM_EVENT) => Ok(Self::StreamEvent),
            EnumValue::Known(wire::AadLayout::AAD_LAYOUT_KV_RECORD) => Ok(Self::KvRecord),
            EnumValue::Known(wire::AadLayout::AAD_LAYOUT_CLAIM_BLOB) => Ok(Self::ClaimBlob),
            EnumValue::Known(wire::AadLayout::AAD_LAYOUT_OBJECT) => Ok(Self::Object),
            EnumValue::Known(wire::AadLayout::AAD_LAYOUT_TOKEN_SET) => Ok(Self::TokenSet),
            EnumValue::Known(wire::AadLayout::AAD_LAYOUT_UNSPECIFIED) => Err(AadLayoutError::Unspecified),
            EnumValue::Unknown(number) => Err(AadLayoutError::Unknown(number)),
        }
    }
}

impl fmt::Display for AadLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LengthPrefixed(Vec<u8>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{len} bytes do not fit a u32 length prefix")]
pub struct LengthPrefixError {
    pub len: usize,
}

impl LengthPrefixed {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, value: &[u8]) -> Result<&mut Self, LengthPrefixError> {
        let len = u32::try_from(value.len()).map_err(|_| LengthPrefixError { len: value.len() })?;
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(value);
        Ok(self)
    }

    pub fn push_raw(&mut self, value: &[u8]) -> &mut Self {
        self.0.extend_from_slice(value);
        self
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcmNonce([u8; 12]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("nonce must be 12 bytes, got {len}")]
pub struct GcmNonceError {
    pub len: usize,
}

impl GcmNonce {
    pub fn new(bytes: [u8; 12]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 12] {
        &self.0
    }
}

impl TryFrom<&[u8]> for GcmNonce {
    type Error = GcmNonceError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        <[u8; 12]>::try_from(bytes)
            .map(Self)
            .map_err(|_| GcmNonceError { len: bytes.len() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedCiphertext(Vec<u8>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("ciphertext must hold at least the 16 byte tag, got {len}")]
pub struct SealedCiphertextError {
    pub len: usize,
}

impl SealedCiphertext {
    pub fn new(bytes: Vec<u8>) -> Result<Self, SealedCiphertextError> {
        if bytes.len() < 16 {
            return Err(SealedCiphertextError { len: bytes.len() });
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The 32-byte AES-256-GCM key scoped to one series and generation.
#[derive(Clone)]
pub struct DataKey {
    key_ref: DataKeyRef,
    bytes: zeroize::Zeroizing<[u8; SECRET_LEN]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("DataKey must be {SECRET_LEN} bytes, got {len}")]
pub struct DataKeyError {
    pub len: usize,
}

impl DataKey {
    /// Imports bytes using the key reference supplied by the trusted key source.
    pub fn new(key_ref: DataKeyRef, bytes: [u8; SECRET_LEN]) -> Self {
        Self::from_zeroizing(key_ref, zeroize::Zeroizing::new(bytes))
    }

    /// Imports already zeroizing bytes using the trusted source's key reference.
    pub fn from_zeroizing(key_ref: DataKeyRef, bytes: zeroize::Zeroizing<[u8; SECRET_LEN]>) -> Self {
        Self { key_ref, bytes }
    }

    /// Imports a byte slice using the trusted source's key reference.
    pub fn try_from_slice(key_ref: DataKeyRef, bytes: &[u8]) -> Result<Self, DataKeyError> {
        if bytes.len() != SECRET_LEN {
            return Err(DataKeyError { len: bytes.len() });
        }
        let mut key = zeroize::Zeroizing::new([0u8; SECRET_LEN]);
        key.copy_from_slice(bytes);
        Ok(Self::from_zeroizing(key_ref, key))
    }

    pub fn key_ref(&self) -> &DataKeyRef {
        &self.key_ref
    }

    pub fn expose_secret(&self) -> &[u8; SECRET_LEN] {
        &self.bytes
    }
}

impl fmt::Debug for DataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DataKey(<redacted>)")
    }
}
secret_bytes!(
    /// The 32-byte key used to name claim-check objects.
    NamingKey,
    NamingKeyError
);
secret_bytes!(
    /// One 32-byte custody share.
    Share,
    ShareError
);

#[derive(Clone, PartialEq, Eq)]
pub struct WrappedDek(Vec<u8>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("wrapped dek must not be empty")]
pub struct WrappedDekError;

impl WrappedDek {
    pub fn new(bytes: Vec<u8>) -> Result<Self, WrappedDekError> {
        if bytes.is_empty() {
            return Err(WrappedDekError);
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for WrappedDek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WrappedDek({} bytes)", self.0.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareWrap {
    kek_ref: KekRef,
    wrapping_algorithm: WrappingAlgorithm,
    wrapped_dek: WrappedDek,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ShareWrapError {
    #[error("wrap has no kek_ref")]
    MissingKekRef,
    #[error("wrap kek_ref is invalid: {0}")]
    KekRef(#[source] KekRefError),
    #[error("wrap algorithm is invalid: {0}")]
    WrappingAlgorithm(#[source] WrappingAlgorithmError),
    #[error("wrapped dek is invalid: {0}")]
    WrappedDek(#[source] WrappedDekError),
}

impl ShareWrap {
    pub fn new(kek_ref: KekRef, wrapping_algorithm: WrappingAlgorithm, wrapped_dek: WrappedDek) -> Self {
        Self {
            kek_ref,
            wrapping_algorithm,
            wrapped_dek,
        }
    }

    pub fn kek_ref(&self) -> &KekRef {
        &self.kek_ref
    }

    pub fn wrapping_algorithm(&self) -> WrappingAlgorithm {
        self.wrapping_algorithm
    }

    pub fn wrapped_dek(&self) -> &WrappedDek {
        &self.wrapped_dek
    }
}

impl TryFrom<&wire::DekWrap> for ShareWrap {
    type Error = ShareWrapError;

    fn try_from(wire: &wire::DekWrap) -> Result<Self, Self::Error> {
        let kek_ref = wire.kek_ref.as_option().ok_or(ShareWrapError::MissingKekRef)?;
        Ok(Self {
            kek_ref: KekRef::new(kek_ref.value.as_str()).map_err(ShareWrapError::KekRef)?,
            wrapping_algorithm: WrappingAlgorithm::try_from(wire.wrapping_algorithm)
                .map_err(ShareWrapError::WrappingAlgorithm)?,
            wrapped_dek: WrappedDek::new(wire.wrapped_dek.clone()).map_err(ShareWrapError::WrappedDek)?,
        })
    }
}

impl From<&ShareWrap> for wire::DekWrap {
    fn from(wrap: &ShareWrap) -> Self {
        Self {
            kek_ref: WireKeyRef {
                value: wrap.kek_ref.as_str().to_owned(),
            }
            .into(),
            wrapping_algorithm: wrap.wrapping_algorithm.to_wire(),
            wrapped_dek: wrap.wrapped_dek.as_bytes().to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareWraps(Vec<ShareWrap>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ShareWrapsError {
    #[error("an envelope needs at least one wrap")]
    Empty,
    #[error("wrap {index} is invalid")]
    Wrap {
        index: usize,
        #[source]
        source: ShareWrapError,
    },
}

impl ShareWraps {
    pub fn new(wraps: Vec<ShareWrap>) -> Result<Self, ShareWrapsError> {
        if wraps.is_empty() {
            return Err(ShareWrapsError::Empty);
        }
        Ok(Self(wraps))
    }

    pub fn as_slice(&self) -> &[ShareWrap] {
        &self.0
    }
}

impl TryFrom<&[wire::DekWrap]> for ShareWraps {
    type Error = ShareWrapsError;

    fn try_from(wire: &[wire::DekWrap]) -> Result<Self, Self::Error> {
        let wraps = wire
            .iter()
            .enumerate()
            .map(|(index, wrap)| ShareWrap::try_from(wrap).map_err(|source| ShareWrapsError::Wrap { index, source }))
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(wraps)
    }
}

impl From<&ShareWraps> for Vec<wire::DekWrap> {
    fn from(wraps: &ShareWraps) -> Self {
        wraps.0.iter().map(wire::DekWrap::from).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DataKeyRef {
    series_id: SeriesId,
    generation: Generation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DataKeyRefError {
    #[error("key_ref has no series_id")]
    MissingSeriesId,
    #[error("key_ref series_id is invalid: {0}")]
    SeriesId(#[source] SeriesIdError),
    #[error("key_ref generation is invalid: {0}")]
    Generation(#[source] GenerationError),
}

impl DataKeyRef {
    pub fn new(series_id: SeriesId, generation: Generation) -> Self {
        Self { series_id, generation }
    }

    pub fn series_id(&self) -> &SeriesId {
        &self.series_id
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }
}

impl TryFrom<&wire::DataKeyRef> for DataKeyRef {
    type Error = DataKeyRefError;

    fn try_from(wire: &wire::DataKeyRef) -> Result<Self, Self::Error> {
        let series_id = wire
            .series_id
            .as_option()
            .ok_or(DataKeyRefError::MissingSeriesId)?
            .value
            .parse::<SeriesId>()
            .map_err(DataKeyRefError::SeriesId)?;
        let generation = Generation::new(wire.generation).map_err(DataKeyRefError::Generation)?;
        Ok(Self { series_id, generation })
    }
}

impl From<&DataKeyRef> for wire::DataKeyRef {
    fn from(key_ref: &DataKeyRef) -> Self {
        Self {
            series_id: wire::DataKeySeriesId {
                value: key_ref.series_id.to_string(),
            }
            .into(),
            generation: key_ref.generation.get(),
        }
    }
}

impl fmt::Display for DataKeyRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.series_id, self.generation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SealingUnits(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{units} sealing units exceed the {} unit cap of one generation", SealingUnits::GENERATION_CAP.get())]
pub struct SealingUnitsError {
    pub units: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{units} sealing units exceed the {} unit cap of one seal", SealingUnits::SEAL_CAP.get())]
pub struct SealTooLargeError {
    pub units: u64,
}

impl SealingUnits {
    pub const ZERO: Self = Self(0);
    pub const GENERATION_CAP: Self = Self(1 << 30);
    pub const SEAL_CAP: Self = Self(1 << 12);

    pub const fn new(units: u64) -> Result<Self, SealingUnitsError> {
        if units > Self::GENERATION_CAP.0 {
            return Err(SealingUnitsError { units });
        }
        Ok(Self(units))
    }

    pub fn for_len(len: usize) -> Result<Self, SealingUnitsError> {
        let len = u64::try_from(len).unwrap_or(u64::MAX);
        Self::new(len.div_ceil(1 << 20).max(1))
    }

    pub fn for_seal(len: usize) -> Result<Self, SealTooLargeError> {
        let len = u64::try_from(len).unwrap_or(u64::MAX);
        let units = len.div_ceil(1 << 20).max(1);
        if units > Self::SEAL_CAP.0 {
            return Err(SealTooLargeError { units });
        }
        Ok(Self(units))
    }

    pub fn checked_add(self, other: Self) -> Result<Self, SealingUnitsError> {
        Self::new(self.0.saturating_add(other.0))
    }

    pub fn checked_sub(self, other: Self) -> Option<Self> {
        self.0.checked_sub(other.0).map(Self)
    }

    pub fn remaining(self) -> Self {
        Self(Self::GENERATION_CAP.0 - self.0)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SealingUnits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
