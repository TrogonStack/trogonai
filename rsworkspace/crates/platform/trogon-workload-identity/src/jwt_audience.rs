use spiffe::TrustDomain;

use crate::JwtVerifierError;
use crate::constants::MAX_JWT_AUDIENCE_BYTES;

/// The one audience a verifier identifies with: an absolute URI naming a single
/// service, such as `spiffe://prod.example.com/reports`.
///
/// A bare trust domain (`example.org`, `spiffe://example.org`,
/// `spiffe://example.org/`), a bare word such as `production` and anything
/// without a scheme and an authority naming a host cannot be built, nor can a
/// `spiffe` audience with a query or fragment, so a verifier can never be
/// configured with an audience broad enough to be replayed elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtAudience(String);

impl JwtAudience {
    pub fn new(value: &str) -> Result<Self, JwtVerifierError> {
        if value.is_empty()
            || value.len() > MAX_JWT_AUDIENCE_BYTES
            || value.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(JwtVerifierError::AudienceInvalid);
        }
        let Some((scheme, rest)) = value.split_once("://") else {
            return Err(if TrustDomain::new(value.to_ascii_lowercase()).is_ok() {
                JwtVerifierError::AudienceIsTrustDomain
            } else {
                JwtVerifierError::AudienceNotSpecific
            });
        };
        if !is_scheme(scheme) {
            return Err(JwtVerifierError::AudienceNotSpecific);
        }
        let authority_and_path = rest.trim_end_matches('/');
        if scheme.eq_ignore_ascii_case("spiffe") {
            if authority_and_path.contains(['?', '#']) {
                return Err(JwtVerifierError::AudienceNotSpecific);
            }
            if !authority_and_path.contains('/') {
                return Err(JwtVerifierError::AudienceIsTrustDomain);
            }
        }
        let authority = authority_and_path
            .split_once(['/', '?', '#'])
            .map_or(authority_and_path, |(authority, _)| authority);
        if host(authority).is_empty() {
            return Err(JwtVerifierError::AudienceNotSpecific);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The host of a URI authority, without the user information before it and
/// the port after it.
fn host(authority: &str) -> &str {
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    match host.strip_prefix('[') {
        Some(literal) => literal.split_once(']').map_or("", |(address, _)| address),
        None => host.split_once(':').map_or(host, |(name, _)| name),
    }
}

fn is_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}
