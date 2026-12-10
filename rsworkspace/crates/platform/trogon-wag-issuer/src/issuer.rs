use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use trogon_key_management::{
    AuthenticatedBinding, JwsAlgorithm, KeyRef, ReadVerificationKeys, SignJws, SigningInput, VerificationKey,
};

use crate::{
    AgentSubject, GrantPolicy, IssuerUrl, JwkError,
    constants::{GRANT_LIFETIME, JTI_BYTES, KEY_SET_MAX_AGE, KEY_SET_PATH, NOT_BEFORE_SKEW, WAG_TYP},
    jwk::{Jwk, PublishedKey},
    key_selection::select_keys,
};

/// Signs grants for one tenant's agents with one custody key.
///
/// The key's private half never leaves custody: the issuer reads the public
/// versions, chooses one, asks custody to sign, and checks the signature
/// against the published key before the grant leaves.
pub struct WagIssuer<K, P> {
    issuer: IssuerUrl,
    keys: K,
    key: KeyRef,
    binding: AuthenticatedBinding,
    policy: P,
}

/// What an agent's runtime asks for: a grant to reach `resource`, which it
/// will spend at the authorization server it discovered, `audience`. The
/// grant's `aud` is always the server pinned for `resource`; `audience` is
/// checked against it so a resource whose metadata now names another server
/// fails here, at issuance, rather than at that server.
pub struct GrantRequest<'a> {
    pub agent: &'a AgentSubject,
    pub resource: &'a str,
    pub audience: &'a str,
}

/// A signed grant. Spend it once, at once; never log or cache it.
pub struct Grant {
    compact: String,
    expires_at: SystemTime,
}

impl Grant {
    pub fn expose(&self) -> &str {
        &self.compact
    }

    pub fn expires_at(&self) -> SystemTime {
        self.expires_at
    }
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("compact", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// The issuer's public documents and how long a verifier may cache them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuerDocuments {
    /// Served at `{issuer}/.well-known/openid-configuration`.
    pub discovery: DiscoveryDocument,
    /// Served at the discovery document's `jwks_uri`.
    pub key_set: KeySet,
    pub cache_control: String,
}

/// The minimal OIDC discovery shape grant receivers parse to find the keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiscoveryDocument {
    pub issuer: String,
    pub jwks_uri: String,
    pub id_token_signing_alg_values_supported: Vec<&'static str>,
    pub response_types_supported: Vec<&'static str>,
    pub subject_types_supported: Vec<&'static str>,
}

/// A JWK Set (RFC 7517) of the published signing keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KeySet {
    keys: Vec<Jwk>,
}

#[derive(Debug, thiserror::Error)]
pub enum IssueError<E: std::error::Error + 'static> {
    #[error("this agent may not get grants for that resource")]
    NotPermitted,
    #[error("the requested audience is not the authorization server pinned for that resource")]
    AudienceMismatch,
    #[error("no key version may sign yet")]
    NoSigningKey,
    #[error("custody could not list the signing key's versions")]
    Keys(#[source] E),
    #[error("custody could not sign")]
    Sign(#[source] E),
    #[error(transparent)]
    UnpublishableKey(#[from] JwkError),
    #[error("custody's signature does not verify under the published key")]
    SignatureMismatch,
    #[error("the clock is before the Unix epoch")]
    Clock,
    #[error("the system random source failed")]
    Random,
    #[error("the grant could not be encoded")]
    Encoding,
}

#[derive(Serialize)]
struct Header<'a> {
    alg: &'static str,
    typ: &'static str,
    kid: &'a str,
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    sub: String,
    aud: &'a str,
    iat: u64,
    nbf: u64,
    exp: u64,
    jti: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    tenant: &'a str,
    agent_id: &'a str,
}

impl<K, P> WagIssuer<K, P>
where
    K: SignJws + ReadVerificationKeys<Error = <K as SignJws>::Error>,
    P: GrantPolicy,
{
    /// `binding` is the authenticated custody context `key` was admitted
    /// for. Its tenant is the partition every grant from this issuer names,
    /// and the only tenant whose agents it signs for.
    pub fn new(issuer: IssuerUrl, keys: K, key: KeyRef, binding: AuthenticatedBinding, policy: P) -> Self {
        Self {
            issuer,
            keys,
            key,
            binding,
            policy,
        }
    }

    /// The custody port this issuer signs through, for operations and tests
    /// that rotate or retire its key.
    pub fn keys(&self) -> &K {
        &self.keys
    }

    /// Signs a fresh grant for `request` as of `now`.
    pub async fn issue(
        &self,
        request: &GrantRequest<'_>,
        now: SystemTime,
    ) -> Result<Grant, IssueError<<K as SignJws>::Error>> {
        let tenant = self.binding.tenant().as_str();
        if request.agent.tenant() != tenant {
            return Err(IssueError::NotPermitted);
        }
        let target = self
            .policy
            .target(request.agent, request.resource)
            .ok_or(IssueError::NotPermitted)?;
        if target.authorization_server().as_str() != request.audience {
            return Err(IssueError::AudienceMismatch);
        }
        let versions = self.versions().await?;
        let signing = select_keys(&versions, now).ok_or(IssueError::NoSigningKey)?.signing;
        let published = PublishedKey::new(signing)?;

        // Whole seconds, so `expires_at` is exactly the grant's `exp`.
        let iat = Duration::from_secs(now.duration_since(UNIX_EPOCH).map_err(|_| IssueError::Clock)?.as_secs());
        let mut jti = [0u8; JTI_BYTES];
        SystemRandom::new().fill(&mut jti).map_err(|_| IssueError::Random)?;
        let header = Header {
            alg: JwsAlgorithm::Es256.name(),
            typ: WAG_TYP,
            kid: &published.jwk.kid,
        };
        let claims = Claims {
            iss: self.issuer.as_str(),
            sub: request.agent.uri(),
            aud: target.authorization_server().as_str(),
            iat: iat.as_secs(),
            nbf: iat.saturating_sub(NOT_BEFORE_SKEW).as_secs(),
            exp: (iat + GRANT_LIFETIME).as_secs(),
            jti: URL_SAFE_NO_PAD.encode(jti),
            scope: (!target.scope().is_empty()).then(|| target.scope().join(" ")),
            tenant,
            agent_id: request.agent.agent(),
        };
        let mut compact = encode_part(&header)?;
        compact.push('.');
        compact.push_str(&encode_part(&claims)?);
        let input = SigningInput::new(compact.as_bytes().to_vec()).map_err(|_| IssueError::Encoding)?;
        let signature = self
            .keys
            .sign_jws(&self.key, signing.version(), &input, &self.binding)
            .await
            .map_err(IssueError::Sign)?;
        if signature.version() != signing.version() || !published.verifies(input.as_bytes(), signature.as_bytes()) {
            return Err(IssueError::SignatureMismatch);
        }
        compact.push('.');
        compact.push_str(&URL_SAFE_NO_PAD.encode(signature.as_bytes()));
        Ok(Grant {
            compact,
            expires_at: UNIX_EPOCH + iat + GRANT_LIFETIME,
        })
    }

    /// The discovery document and key set a receiver reads as of `now`.
    /// Serve the discovery document at `{issuer}/`[`DISCOVERY_PATH`](crate::constants::DISCOVERY_PATH).
    pub async fn documents(&self, now: SystemTime) -> Result<IssuerDocuments, IssueError<<K as SignJws>::Error>> {
        let versions = self.versions().await?;
        let selection = select_keys(&versions, now).ok_or(IssueError::NoSigningKey)?;
        let keys = selection
            .published
            .iter()
            .map(|key| PublishedKey::new(key).map(|published| published.jwk))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(IssuerDocuments {
            discovery: self.discovery(),
            key_set: KeySet { keys },
            cache_control: cache_control(),
        })
    }

    /// The discovery document alone; it names no key, so custody is not read.
    pub fn discovery(&self) -> DiscoveryDocument {
        DiscoveryDocument {
            issuer: self.issuer.as_str().to_owned(),
            jwks_uri: self.issuer.document(KEY_SET_PATH),
            id_token_signing_alg_values_supported: vec![JwsAlgorithm::Es256.name()],
            response_types_supported: vec!["id_token"],
            subject_types_supported: vec!["public"],
        }
    }

    async fn versions(&self) -> Result<Vec<VerificationKey>, IssueError<<K as SignJws>::Error>> {
        self.keys
            .verification_keys(&self.key, &self.binding)
            .await
            .map_err(IssueError::Keys)
    }
}

pub(crate) fn cache_control() -> String {
    format!("public, max-age={}", KEY_SET_MAX_AGE.as_secs())
}

fn encode_part<E: std::error::Error + 'static>(value: &impl Serialize) -> Result<String, IssueError<E>> {
    let json = serde_json::to_vec(value).map_err(|_| IssueError::Encoding)?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}
