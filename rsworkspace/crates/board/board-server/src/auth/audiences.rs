use std::sync::Arc;

use a2a_auth_callout::{
    AudienceAccount, AuthCalloutError, VerifiedCredential,
    credentials::oidc::{BearerToken, OidcVerifier},
    error::CredentialError,
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;

mod constants;
use constants::{AUDIENCE_CLAIM, AUTHORIZED_PARTY_CLAIM, UNAUTHORIZED_PARTY};

/// The audiences Board accepts on a bearer token: the primary audience first, then any additional ones.
///
/// `additional` is a comma separated list. Blank entries are dropped, repeats are collapsed, and the primary
/// audience stays first so that everything that needs one audience (discovery, sign-in) keeps using it.
pub fn accepted_audiences(primary: &str, additional: Option<&str>) -> Result<Vec<String>> {
    let primary = primary.trim();
    ensure!(!primary.is_empty(), "OIDC audience is required");
    let mut accepted = vec![primary.to_string()];
    for audience in additional.unwrap_or_default().split(',').map(str::trim) {
        if !audience.is_empty() && !accepted.iter().any(|known| known == audience) {
            accepted.push(audience.to_string());
        }
    }
    Ok(accepted)
}

/// Holds a token accepted for an additional audience to that audience's own client.
///
/// A token whose `aud` holds the primary audience passes exactly as `inner` decides. One accepted only through an
/// additional audience must also carry an `azp` equal to that same audience, so a token the IdP issued to some other
/// client that merely lists the Console's client id among its audiences cannot reach Board.
pub struct AuthorizedParties {
    inner: Arc<dyn OidcVerifier>,
    primary: String,
    additional: Vec<String>,
}

impl AuthorizedParties {
    /// `audiences` is the list from [`accepted_audiences`]: the primary audience first, then the additional ones.
    pub fn new(inner: Arc<dyn OidcVerifier>, audiences: &[String]) -> Result<Self> {
        let (primary, additional) = audiences
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("OIDC audience is required"))?;
        Ok(Self {
            inner,
            primary: primary.clone(),
            additional: additional.to_vec(),
        })
    }

    fn admits(&self, claims: &Value) -> bool {
        let audiences: Vec<&str> = match claims.get(AUDIENCE_CLAIM) {
            Some(Value::String(audience)) => vec![audience.as_str()],
            Some(Value::Array(audiences)) => audiences.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if audiences.contains(&self.primary.as_str()) {
            return true;
        }
        claims
            .get(AUTHORIZED_PARTY_CLAIM)
            .and_then(Value::as_str)
            .is_some_and(|party| audiences.contains(&party) && self.additional.iter().any(|known| known == party))
    }
}

fn claims(token: &BearerToken) -> Option<Value> {
    let (_, remainder) = token.as_str().split_once('.')?;
    let (payload, _) = remainder.split_once('.')?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

#[async_trait::async_trait]
impl OidcVerifier for AuthorizedParties {
    async fn verify(
        &self,
        token: &BearerToken,
        account: &AudienceAccount,
    ) -> Result<VerifiedCredential, AuthCalloutError> {
        let verified = self.inner.verify(token, account).await?;
        if !claims(token).is_some_and(|claims| self.admits(&claims)) {
            return Err(AuthCalloutError::CredentialVerification(
                CredentialError::InvalidCredentials(UNAUTHORIZED_PARTY.to_string()),
            ));
        }
        Ok(verified)
    }
}

#[cfg(test)]
mod tests;
