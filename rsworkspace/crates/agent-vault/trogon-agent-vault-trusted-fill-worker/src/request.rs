//! A sign-in request, validated.

use trogon_agent_vault_domain::domain::{SecretRef, SecretVersion, Website};
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use crate::failure::FillFailure;
use crate::origin::Origin;

/// The longest username the worker will type.
const USERNAME_MAX_LEN: usize = 512;
/// The longest idempotency key the worker accepts.
const KEY_MAX_LEN: usize = 256;

/// Everything a sign-in needs, parsed from the wire. It holds no password.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub secret_ref: SecretRef,
    pub secret_version: SecretVersion,
    pub username: String,
    pub allowed_origin: Origin,
    pub session_id: String,
    pub idempotency_key: String,
}

impl SignIn {
    pub fn parse(request: &proto::TrustedFillSignInRequest) -> Result<Self, FillFailure> {
        let invalid = |what: &str| FillFailure::InvalidRequest(what.to_owned());
        let secret_ref = SecretRef::parse(request.secret_ref.clone()).map_err(|_| invalid("secret_ref"))?;
        let secret_version = SecretVersion::new(request.secret_version).map_err(|_| invalid("secret_version"))?;
        if request.username.is_empty() || request.username.len() > USERNAME_MAX_LEN {
            return Err(invalid("username"));
        }
        let website = Website::parse(request.website.clone()).map_err(|_| invalid("website"))?;
        let allowed_origin = Origin::allowed(website.as_str(), request.allowed_origin.as_deref())
            .map_err(|_| invalid("allowed_origin"))?;
        if request.session_id.is_empty() {
            return Err(invalid("session_id"));
        }
        if request.idempotency_key.is_empty() || request.idempotency_key.len() > KEY_MAX_LEN {
            return Err(invalid("idempotency_key"));
        }
        Ok(Self {
            secret_ref,
            secret_version,
            username: request.username.clone(),
            allowed_origin,
            session_id: request.session_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> proto::TrustedFillSignInRequest {
        proto::TrustedFillSignInRequest {
            secret_ref: "vault-item/abc".into(),
            username: "alice@example.com".into(),
            website: "example.com".into(),
            session_id: "page-1".into(),
            idempotency_key: "agent-vault:attempt:1".into(),
            secret_version: 2,
            allowed_origin: None,
        }
    }

    #[test]
    fn a_complete_request_parses() {
        let parsed = SignIn::parse(&valid()).unwrap();
        assert_eq!(parsed.secret_version.get(), 2);
        assert!(parsed.allowed_origin.matches_page("https://example.com/login"));
    }

    #[test]
    fn each_missing_or_bad_field_is_refused() {
        type Change = fn(&mut proto::TrustedFillSignInRequest);
        let cases: [(&str, Change); 7] = [
            ("secret_ref", |r| r.secret_ref = String::new()),
            ("secret_version", |r| r.secret_version = 0),
            ("username", |r| r.username = String::new()),
            ("website", |r| r.website = "not a host".into()),
            ("allowed_origin", |r| r.allowed_origin = Some("https://evil.com".into())),
            ("session_id", |r| r.session_id = String::new()),
            ("idempotency_key", |r| r.idempotency_key = String::new()),
        ];
        for (field, change) in cases {
            let mut request = valid();
            change(&mut request);
            assert_eq!(
                SignIn::parse(&request).unwrap_err(),
                FillFailure::InvalidRequest(field.to_owned())
            );
        }
    }
}
