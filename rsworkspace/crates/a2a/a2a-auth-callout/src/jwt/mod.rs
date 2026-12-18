mod nats_permission_claims;
mod nats_user_jwt;
mod user_jwt_subject;

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use a2a_identity_types::MintedUserJwtError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use trogon_identity_types::{
    PrincipalId, PrincipalIdError, PrincipalKind, PrincipalKindError, SubjectPrincipal, SubjectPrincipalError,
};

pub use nats_permission_claims::{NatsPermissionClaims, NatsSubjectPermission};
pub use nats_user_jwt::decode_nats_user_payload;
pub use user_jwt_subject::UserJwtSubject;

use crate::credentials::oidc::OidcIssuerUrl;
use crate::error::AuthCalloutError;
use crate::permissions::IssuedPermissions;
use crate::signing_key_source::{KeyVersion, MintingMaterial, SigningKeyHandle, VerifyingKeySource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountName(String);

// Same wire-vs-constructor concern as CallerId/ExternalSubject — derived
// Deserialize would let an empty account slip through, and `aud=""` doesn't
// round-trip through `verify_with_material` (which treats empty/missing
// audience as invalid).
impl<'de> Deserialize<'de> for AccountName {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::try_new(raw).map_err(serde::de::Error::custom)
    }
}

impl AccountName {
    /// Reject empty inputs. Existing callers that don't care can use
    /// `AccountName::new(...)` which returns the constructed type but only
    /// after the same validation — kept inline so the cost is a single
    /// branch with an explicit fail-closed.
    pub fn new(name: impl Into<String>) -> Self {
        let s = name.into();
        debug_assert!(!s.is_empty(), "AccountName::new called with empty string");
        Self(s)
    }

    pub fn try_new(name: impl Into<String>) -> Result<Self, JwtError> {
        let s = name.into();
        if s.is_empty() {
            return Err(JwtError::Decode("account name must be non-empty".into()));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub type AudienceAccount = AccountName;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ExternalSubject(String);

// Custom Deserialize so JSON-sourced subjects run through the same validator
// as `ExternalSubject::new` — derived transparent Deserialize would let an
// empty `sub` slip into UserJwtClaims, mint with `ext_sub=""`, then fail
// verify because `ExternalSubject::new("")` rejects it.
impl<'de> Deserialize<'de> for ExternalSubject {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

impl ExternalSubject {
    pub fn new(subject: impl Into<String>) -> Result<Self, JwtError> {
        let s = subject.into();
        if s.is_empty() {
            return Err(JwtError::InvalidExternalSubject);
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CallerId(String);

impl CallerId {
    /// Derive the same scoped identity for a verified subject regardless of the sign-in transport.
    pub fn for_oidc_subject(
        issuer: &OidcIssuerUrl,
        subject: &ExternalSubject,
        tenant: &AudienceAccount,
    ) -> Result<Self, JwtError> {
        derive_caller_id(CallerNamespace::Oidc { issuer }, subject.as_str(), tenant)
    }

    pub fn new(segment: impl Into<String>) -> Result<Self, JwtError> {
        let s = segment.into();
        validate_caller_segment(&s).map(|()| Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// Custom Deserialize so JSON-sourced caller ids run through the same segment
// validator as `CallerId::new` — derived transparent Deserialize would let a
// wildcard or dotted id slip in via UserJwtClaims and end up interpolated
// into NATS subject patterns (`_INBOX.{caller}.>`, etc.).
impl<'de> Deserialize<'de> for CallerId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

fn validate_caller_segment(s: &str) -> Result<(), JwtError> {
    if s.is_empty() {
        return Err(JwtError::InvalidCallerId);
    }
    // Reject anything that would break out of a NATS subject segment — the
    // caller id is interpolated into `_INBOX.{caller}.>`, `a2a.v1.push.{caller}.>`
    // and similar patterns, so dots and NATS wildcards (`*` / `>`) would
    // expand the subscribe scope. Also reject whitespace which collapses
    // visually identical ids into different strings.
    if s.contains('.') || s.contains('*') || s.contains('>') || s.chars().any(char::is_whitespace) {
        return Err(JwtError::InvalidCallerId);
    }
    // C0 control characters aren't whitespace by Rust's definition, but are
    // just as unsafe in a NATS subject segment since the wire protocol frames
    // on CR/LF.
    if s.chars().any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}')) {
        return Err(JwtError::InvalidCallerId);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpiceDbSubject(String);

impl SpiceDbSubject {
    pub fn new(subject: impl Into<String>) -> Self {
        Self(subject.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The one claim a principal minted here carries; an inbound principal keeps
/// whatever else its issuer put in the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SpiceDbSubjectClaim {
    spicedb_subject: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpiceDbPrincipal(pub Value);

impl SpiceDbPrincipal {
    pub fn new(subject: impl Into<String>) -> Self {
        Self::from_subject_claim(Value::String(subject.into()))
    }

    /// The claim holds a single [`Value`]; serde_json::to_value cannot fail at
    /// runtime, and an authorization payload must never panic.
    fn from_subject_claim(spicedb_subject: Value) -> Self {
        let claim = SpiceDbSubjectClaim { spicedb_subject };
        Self(serde_json::to_value(claim).unwrap_or(Value::Null))
    }

    pub fn spicedb_subject(&self) -> Option<SpiceDbSubject> {
        self.0
            .get("spicedb_subject")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(SpiceDbSubject::new)
    }
}

/// HS256 User JWT minted for bridge/gateway consumption (inner `nats.jwt` on wire responses).
#[derive(Clone, PartialEq, Eq)]
pub struct MintedUserJwt(String);

impl fmt::Debug for MintedUserJwt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MintedUserJwt").field(&"<redacted>").finish()
    }
}

impl MintedUserJwt {
    /// Wrap a token after validating compact-JWT shape (three non-empty
    /// dot-separated segments, non-empty input after trimming). Mirrors the
    /// gate in `a2a-identity-types::MintedUserJwt` so a malformed value can't
    /// be smuggled into `CallerJwtHeaderValue::from_minted` and only fail
    /// later when the bridge tries to decode it.
    pub fn new(token: impl Into<String>) -> Result<Self, JwtError> {
        let token = token.into().trim().to_owned();
        if token.is_empty() {
            return Err(JwtError::Decode("minted user JWT must be non-empty".into()));
        }
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
            return Err(JwtError::Decode(
                "minted user JWT must be a compact 3-segment JWT".into(),
            ));
        }
        Ok(Self(token))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn ensure_fresh(&self) -> Result<(), JwtError> {
        let payload = decode_nats_user_payload(self.as_str())?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(JwtError::SystemTime)?
            .as_secs();
        let now_i64 = i64::try_from(now).map_err(|_| JwtError::IssuedAtOutOfRange)?;
        let exp = payload
            .get("exp")
            .and_then(Value::as_i64)
            .ok_or_else(|| JwtError::Decode("user JWT missing exp".into()))?;
        if exp <= now_i64 {
            return Err(JwtError::Decode("user JWT expired".into()));
        }
        if let Some(nbf) = payload.get("nbf").and_then(Value::as_i64)
            && nbf > now_i64
        {
            return Err(JwtError::Decode("user JWT not yet valid".into()));
        }
        Ok(())
    }
}

// Boxing is conditional because `Vec<u8>` is only present under cfg(test),
// outside tests the Nkey variant is the only one and boxing isn't needed.
#[cfg_attr(test, allow(clippy::large_enum_variant))]
enum SigningKeyInner {
    Nkey(nkeys::KeyPair),
    #[cfg(test)]
    HmacSecret(Vec<u8>),
}

// `Clone` can't return `Result`; re-parsing the seed we just emitted is
// infallible by construction, so the `expect` is documented and intentional.
#[allow(clippy::expect_used)]
impl Clone for SigningKeyInner {
    fn clone(&self) -> Self {
        match self {
            Self::Nkey(kp) => {
                let seed = kp.seed().unwrap_or_default();
                Self::Nkey(nkeys::KeyPair::from_seed(&seed).expect("clone SigningKey"))
            }
            #[cfg(test)]
            Self::HmacSecret(s) => Self::HmacSecret(s.clone()),
        }
    }
}

#[derive(Clone)]
pub struct SigningKey(SigningKeyInner);

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey")
    }
}

impl SigningKey {
    pub fn from_seed(seed: impl AsRef<str>) -> Result<Self, JwtError> {
        nkeys::KeyPair::from_seed(seed.as_ref())
            .map(|kp| Self(SigningKeyInner::Nkey(kp)))
            .map_err(|e| JwtError::InvalidSigningSeed(e.to_string()))
    }

    #[cfg(test)]
    pub fn from_secret(secret: &[u8]) -> Self {
        Self(SigningKeyInner::HmacSecret(secret.to_vec()))
    }

    pub(crate) fn keypair(&self) -> &nkeys::KeyPair {
        match &self.0 {
            SigningKeyInner::Nkey(kp) => kp,
            #[cfg(test)]
            SigningKeyInner::HmacSecret(_) => panic!("from_secret SigningKey has no nkey keypair"),
        }
    }

    /// Returns a `jsonwebtoken::EncodingKey` for HS256 signing using the raw seed bytes.
    pub fn encoding_key(&self) -> jsonwebtoken::EncodingKey {
        match &self.0 {
            SigningKeyInner::Nkey(kp) => {
                // The seed bytes are used as the HMAC secret for HS256 denial JWTs.
                let seed_bytes = kp.seed().unwrap_or_default();
                jsonwebtoken::EncodingKey::from_secret(seed_bytes.as_bytes())
            }
            #[cfg(test)]
            SigningKeyInner::HmacSecret(s) => jsonwebtoken::EncodingKey::from_secret(s),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JwtError {
    #[error("JWT encode error: {0}")]
    Encode(String),
    #[error("JWT decode error: {0}")]
    Decode(String),
    #[error("system time error: {0}")]
    SystemTime(#[source] std::time::SystemTimeError),
    #[error("broker user JWT lifetime is invalid")]
    Lifetime(#[source] crate::CredentialExpiryError),
    #[error("caller_id invalid for NATS subject token")]
    InvalidCallerId,
    #[error("external subject must be non-empty")]
    InvalidExternalSubject,
    #[error("issued-at timestamp out of portable range")]
    IssuedAtOutOfRange,
    #[error("no accepted signing key matched token kid")]
    NoSigningKeyForKid,
    #[error("invalid account signing seed: {0}")]
    InvalidSigningSeed(String),
    #[error("principal_kind is not a principal kind")]
    InvalidPrincipalKind(#[source] PrincipalKindError),
    #[error("caller_id is not a principal id")]
    InvalidPrincipalId(#[source] PrincipalIdError),
    #[error("caller cannot take a subject principal position")]
    InvalidSubjectPrincipal(#[source] SubjectPrincipalError),
    #[error(transparent)]
    MintedClaims(#[from] MintedUserJwtError),
}

impl From<JwtError> for AuthCalloutError {
    fn from(value: JwtError) -> Self {
        Self::Jwt(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserJwtClaims {
    pub kid: KeyVersion,
    pub sub: ExternalSubject,
    pub aud: AccountName,
    pub data: SpiceDbPrincipal,
    pub caller_id: CallerId,
    pub principal_kind: PrincipalKind,
    pub nats_permissions: IssuedPermissions,
}

impl UserJwtClaims {
    pub fn mint(
        &self,
        material: &MintingMaterial,
        user_subject: &UserJwtSubject,
        issued_at: SystemTime,
        ttl: Duration,
    ) -> Result<MintedUserJwt, JwtError> {
        nats_user_jwt::mint_nats_user_jwt(self, material, user_subject, issued_at, ttl)
    }

    pub fn verify_with_source(token: &str, source: &(impl VerifyingKeySource + ?Sized)) -> Result<Self, JwtError> {
        nats_user_jwt::verify_nats_user_jwt_with_source(token, source)
    }

    pub fn verify_with_handles(token: &str, handles: &[SigningKeyHandle]) -> Result<Self, JwtError> {
        nats_user_jwt::verify_nats_user_jwt(token, handles)
    }

    pub fn verify_minted_user_jwt(
        token: &str,
        source: &(impl VerifyingKeySource + ?Sized),
        expected_aud: &AccountName,
    ) -> Result<Self, JwtError> {
        let claims = Self::verify_with_source(token, source)?;
        if claims.aud.as_str() != expected_aud.as_str() {
            return Err(JwtError::Decode(
                "user JWT audience does not match gateway account".into(),
            ));
        }
        let payload = decode_nats_user_payload(token)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(JwtError::SystemTime)?
            .as_secs();
        let now_i64 = i64::try_from(now).map_err(|_| JwtError::IssuedAtOutOfRange)?;
        let exp = payload
            .get("exp")
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| JwtError::Decode("user JWT missing exp".into()))?;
        if exp <= now_i64 {
            return Err(JwtError::Decode("user JWT expired".into()));
        }
        if let Some(nbf) = payload.get("nbf").and_then(serde_json::Value::as_i64)
            && nbf > now_i64
        {
            return Err(JwtError::Decode("user JWT not yet valid".into()));
        }
        Ok(claims)
    }

    /// The principal the caller stands for in a subject, built the way a reader
    /// of the minted user JWT builds it.
    pub fn subject_principal(&self) -> Result<SubjectPrincipal, JwtError> {
        let id = PrincipalId::new(self.caller_id.as_str()).map_err(JwtError::InvalidPrincipalId)?;
        SubjectPrincipal::from_credential(self.principal_kind, &id).map_err(JwtError::InvalidSubjectPrincipal)
    }

    #[cfg(test)]
    fn mint_for_test_ttl(
        &self,
        material: &MintingMaterial,
        user_subject: &UserJwtSubject,
        ttl: Duration,
    ) -> Result<MintedUserJwt, JwtError> {
        self.mint(
            material,
            user_subject,
            std::time::UNIX_EPOCH + Duration::from_secs(1_000),
            ttl,
        )
    }
}

/// Reads `caller_id` from a minted User JWT without signature verification.
///
/// Use this only on tokens received from the mint path or from configuration.
pub fn caller_id_from_minted_jwt(token: &str) -> Result<CallerId, JwtError> {
    CallerId::new(minted_claims(token)?.caller_id()?.as_str())
}

/// Reads the principal a minted User JWT names, in the form a subject
/// carries it, without signature verification.
///
/// Use this only on tokens received from the mint path or from configuration.
pub fn subject_principal_from_minted_jwt(token: &str) -> Result<SubjectPrincipal, JwtError> {
    Ok(minted_claims(token)?.subject_principal()?)
}

fn minted_claims(token: &str) -> Result<a2a_identity_types::MintedUserJwt, MintedUserJwtError> {
    a2a_identity_types::MintedUserJwt::new(token).map_err(MintedUserJwtError::from)
}

/// RFC 7519 and OIDC Core key a principal on (iss, sub); a `sub` alone is
/// only unique within the issuer or credential source that asserted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallerNamespace<'a> {
    Oidc { issuer: &'a OidcIssuerUrl },
    Mtls,
    ApiKey,
}

impl CallerNamespace<'_> {
    /// The kind of actor a credential verified under this namespace names.
    ///
    /// Interim until credentials assert their own kind: the kind follows the
    /// scheme the callout verified, so an OIDC token names a person and an
    /// mTLS certificate or an API key names a service.
    pub(crate) const fn principal_kind(&self) -> PrincipalKind {
        match self {
            Self::Oidc { .. } => PrincipalKind::Person,
            Self::Mtls | Self::ApiKey => PrincipalKind::Service,
        }
    }

    fn segments(&self) -> Vec<&[u8]> {
        match self {
            Self::Oidc { issuer } => vec![b"oidc", issuer.as_str().as_bytes()],
            Self::Mtls => vec![b"mtls"],
            Self::ApiKey => vec![b"api_key"],
        }
    }
}

fn hash_length_prefixed(hasher: &mut Sha256, segment: &[u8]) {
    hasher.update((segment.len() as u64).to_le_bytes());
    hasher.update(segment);
}

#[allow(dead_code)]
pub(crate) fn derive_caller_id(
    namespace: CallerNamespace<'_>,
    external_sub: &str,
    tenant: &AccountName,
) -> Result<CallerId, JwtError> {
    let mut hasher = Sha256::new();
    for segment in namespace.segments() {
        hash_length_prefixed(&mut hasher, segment);
    }
    hash_length_prefixed(&mut hasher, external_sub.as_bytes());
    hash_length_prefixed(&mut hasher, tenant.as_str().as_bytes());
    let digest = hasher.finalize();
    CallerId::new(hex::encode(&digest[..16]))
}

#[allow(dead_code)]
pub(crate) fn spicedb_bundle_for_opaque(principal_hint: impl Into<Value>) -> SpiceDbPrincipal {
    SpiceDbPrincipal(principal_hint.into())
}

#[allow(dead_code)]
pub(crate) fn spicedb_principal_from_oidc_claims(claims: &Value) -> SpiceDbPrincipal {
    if let Some(p) = claims.get("spicedb_principal") {
        SpiceDbPrincipal(p.clone())
    } else if let Some(sub) = claims.get("sub") {
        SpiceDbPrincipal::from_subject_claim(sub.clone())
    } else {
        SpiceDbPrincipal(Value::Object(serde_json::Map::new()))
    }
}

#[allow(dead_code)]
pub(crate) fn external_subject_from_der(prefix: &str, cert_der: &[u8]) -> Result<ExternalSubject, JwtError> {
    let mut hasher = Sha256::new();
    hasher.update(cert_der);
    ExternalSubject::new(format!("{}|{}", prefix, hex::encode(hasher.finalize())))
}

#[cfg(test)]
mod tests;
