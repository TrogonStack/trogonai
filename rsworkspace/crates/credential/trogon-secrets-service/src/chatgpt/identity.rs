use aws_lc_rs::constant_time;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use super::{ChatGpt, Error, token::document};

#[derive(Deserialize)]
struct KeySet {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    kid: Option<String>,
    kty: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    purpose: Option<String>,
    key_ops: Option<Vec<String>>,
    n: Option<String>,
    e: Option<String>,
}

impl KeySet {
    fn verifier(&self, kid: &str) -> Result<DecodingKey, Error> {
        let mut matches = self.keys.iter().filter(|key| key.kid.as_deref() == Some(kid));
        let key = matches.next().ok_or(Error::Identity)?;
        if kid.is_empty()
            || matches.next().is_some()
            || key.kty != "RSA"
            || key.alg.as_deref().is_some_and(|alg| alg != "RS256")
            || key.purpose.as_deref().is_some_and(|usage| usage != "sig")
            || key
                .key_ops
                .as_ref()
                .is_some_and(|ops| !ops.iter().any(|op| op == "verify"))
        {
            return Err(Error::Identity);
        }
        let n = key.n.as_deref().ok_or(Error::Identity)?;
        let e = key.e.as_deref().ok_or(Error::Identity)?;
        let modulus = URL_SAFE_NO_PAD.decode(n).map_err(|_| Error::Identity)?;
        if !(256..=1024).contains(&modulus.len()) || (modulus.len() == 256 && modulus[0] < 128) {
            return Err(Error::Identity);
        }
        DecodingKey::from_rsa_components(n, e).map_err(|_| Error::Identity)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    exp: i64,
    iat: i64,
    aud: Audience,
    #[serde(default, deserialize_with = "super::present")]
    nonce: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    azp: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    at_hash: Option<String>,
}

impl ChatGpt {
    pub(super) async fn verify_identity(
        &self,
        token: &str,
        client: &str,
        nonce: Option<&str>,
        access: &str,
    ) -> Result<String, Error> {
        let header = decode_header(token).map_err(|_| Error::Identity)?;
        let kid = header.kid.ok_or(Error::Identity)?;
        if header.alg != Algorithm::RS256 || header.crit.is_some() || header.jwk.is_some() || header.jku.is_some() {
            return Err(Error::Identity);
        }
        let keys: KeySet = document(self.http.get(format!("{}/.well-known/jwks.json", self.issuer)))
            .await
            .map_err(|_| Error::Identity)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&[client]);
        validation.set_required_spec_claims(&["iss", "sub", "exp", "aud"]);
        validation.validate_nbf = true;
        validation.leeway = 15;
        let claims = decode::<Claims>(token, &keys.verifier(&kid)?, &validation)
            .map_err(|_| Error::Identity)?
            .claims;
        let authorized = match claims.aud {
            Audience::Single(aud) => aud == client,
            Audience::Many(aud) => aud.iter().any(|a| a == client) && (aud.len() == 1 || claims.azp.is_some()),
        };
        if !authorized
            || claims.azp.as_deref().is_some_and(|azp| azp != client)
            || claims.sub.is_empty()
            || claims.sub.chars().any(char::is_control)
            || claims.iat <= 0
            || claims.exp <= claims.iat
            || claims.iat > OffsetDateTime::now_utc().unix_timestamp() + 15
        {
            return Err(Error::Identity);
        }
        if let Some(expected) = nonce {
            let received = claims.nonce.as_deref().ok_or(Error::Identity)?;
            constant_time::verify_slices_are_equal(received.as_bytes(), expected.as_bytes())
                .map_err(|_| Error::Identity)?;
        }
        if let Some(received) = claims.at_hash {
            let expected = URL_SAFE_NO_PAD.encode(&Sha256::digest(access.as_bytes())[..16]);
            constant_time::verify_slices_are_equal(received.as_bytes(), expected.as_bytes())
                .map_err(|_| Error::Identity)?;
        }
        let subject =
            serde_json::to_vec(&[self.issuer.as_str(), client, claims.sub.as_str()]).map_err(|_| Error::Identity)?;
        Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(subject)))
    }
}
