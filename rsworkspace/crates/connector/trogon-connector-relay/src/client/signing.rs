use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use buffa::{Message as _, MessageField};
use ed25519_dalek::{Signer as _, SigningKey};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use trogon_aauth_verify::jwk_thumbprint;
use trogonai_proto::connections::access::v1alpha1::ProxyRequestContext;
use trogonai_proto::connections::types::v1alpha1::ProxyBindingRef;

use super::RelayFetch;
use super::constants::{MAX_PROOF_LIFETIME_SECS, RELAY_PATH_PREFIX};

#[derive(Serialize)]
struct PublicJwk {
    crv: &'static str,
    kty: &'static str,
    x: String,
}

#[derive(Clone)]
pub struct RelayConfirmationKey {
    signing: SigningKey,
    public_jwk: Value,
    key_id: String,
}

impl std::fmt::Debug for RelayConfirmationKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayConfirmationKey")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

impl RelayConfirmationKey {
    pub fn from_seed(seed: [u8; 32]) -> Result<Self, RelayRequestError> {
        let signing = SigningKey::from_bytes(&seed);
        let public_jwk = serde_json::to_value(PublicJwk {
            crv: "Ed25519",
            kty: "OKP",
            x: URL_SAFE_NO_PAD.encode(signing.verifying_key().to_bytes()),
        })
        .map_err(|_| RelayRequestError::Signing)?;
        let key_id = jwk_thumbprint(&public_jwk).map_err(|_| RelayRequestError::Signing)?;
        Ok(Self {
            signing,
            public_jwk,
            key_id,
        })
    }

    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    #[must_use]
    pub const fn public_jwk(&self) -> &Value {
        &self.public_jwk
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignedRelayRequest {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl SignedRelayRequest {
    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayRequestError {
    #[error("the relay origin is not a valid HTTPS origin")]
    InvalidRelayOrigin,
    #[error("the fetch request is invalid: {0}")]
    InvalidRequest(&'static str),
    #[error("the fetch request header is invalid: {0}")]
    InvalidHeader(String),
    #[error("the relay request could not be signed")]
    Signing,
}

pub(crate) fn validate_relay_origin(origin: &str) -> Result<(), RelayRequestError> {
    super::super::execution::http_ingress::TrustedHttpsOrigin::parse(origin)
        .map(|_| ())
        .map_err(|_| RelayRequestError::InvalidRelayOrigin)
}

pub(crate) fn sign_fetch(
    relay_origin: &str,
    key: &RelayConfirmationKey,
    fetch: &RelayFetch,
) -> Result<SignedRelayRequest, RelayRequestError> {
    validate_relay_origin(relay_origin)?;
    if fetch.method.is_empty() || !is_supported_method(&fetch.method) {
        return Err(RelayRequestError::InvalidRequest("method"));
    }
    if !fetch.path_and_query.starts_with('/') || fetch.path_and_query.contains('#') {
        return Err(RelayRequestError::InvalidRequest("path"));
    }
    if fetch.invocation_id.value.is_empty()
        || fetch
            .grant_ref
            .grant_id
            .as_option()
            .is_none_or(|id| id.value.is_empty())
        || fetch.binding_id.value.is_empty()
    {
        return Err(RelayRequestError::InvalidRequest("identity"));
    }
    let lifetime = fetch
        .expires_at
        .checked_sub(fetch.created_at)
        .ok_or(RelayRequestError::InvalidRequest("proof lifetime"))?;
    if lifetime <= 0 || lifetime > MAX_PROOF_LIFETIME_SECS {
        return Err(RelayRequestError::InvalidRequest("proof lifetime"));
    }
    if fetch.content_type.is_empty() || fetch.content_type.contains(['\r', '\n']) {
        return Err(RelayRequestError::InvalidRequest("content type"));
    }
    if fetch
        .file_import_id
        .as_ref()
        .is_some_and(|file_import_id| file_import_id.value.is_empty())
        || (fetch.provider_account.is_some() && fetch.file_import_id.is_none())
        || fetch
            .provider_account
            .as_ref()
            .is_some_and(|account| account.account.is_none())
    {
        return Err(RelayRequestError::InvalidRequest("workload context"));
    }

    let mut extra_headers = fetch.headers.clone();
    extra_headers.sort_by(|left, right| left.0.cmp(&right.0));
    let mut extra_names = Vec::with_capacity(extra_headers.len());
    for (name, value) in &extra_headers {
        if !is_field_name(name)
            || is_reserved_header(name)
            || value.contains(['\r', '\n'])
            || extra_names.iter().any(|seen: &String| seen == name)
        {
            return Err(RelayRequestError::InvalidHeader(name.clone()));
        }
        extra_names.push(name.clone());
    }

    let context = ProxyRequestContext {
        binding_ref: MessageField::some(ProxyBindingRef {
            grant_ref: MessageField::some(fetch.grant_ref.clone()),
            binding_id: MessageField::some(fetch.binding_id.clone()),
        }),
        invocation_id: MessageField::some(fetch.invocation_id.clone()),
        file_import_id: match fetch.file_import_id.clone() {
            Some(file_import_id) => MessageField::some(file_import_id),
            None => MessageField::none(),
        },
        provider_account: match fetch.provider_account.clone() {
            Some(provider_account) => MessageField::some(provider_account),
            None => MessageField::none(),
        },
    };
    let context = URL_SAFE_NO_PAD.encode(context.encode_to_vec());
    let digest = format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(&fetch.body)));
    let url = format!("{relay_origin}{RELAY_PATH_PREFIX}{}", fetch.path_and_query);
    let components = std::iter::once("@method".to_owned())
        .chain(std::iter::once("@target-uri".to_owned()))
        .chain([
            "content-digest".to_owned(),
            "trogon-connection-context".to_owned(),
            "accept-encoding".to_owned(),
            "content-type".to_owned(),
        ])
        .chain(extra_names.iter().cloned())
        .collect::<Vec<_>>();
    let component_list = components
        .iter()
        .map(|component| format!("\"{component}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let parameters = format!(
        "({component_list});created={};expires={};nonce=\"{}\";keyid=\"{}\";alg=\"ed25519\"",
        fetch.created_at, fetch.expires_at, fetch.invocation_id.value, key.key_id
    );
    let mut base = String::new();
    for component in &components {
        let value = match component.as_str() {
            "@method" => fetch.method.to_ascii_uppercase(),
            "@target-uri" => url.clone(),
            "content-digest" => digest.clone(),
            "trogon-connection-context" => context.clone(),
            "accept-encoding" => "identity".to_owned(),
            "content-type" => normalize_field_value(&fetch.content_type),
            name => {
                let value = extra_headers
                    .iter()
                    .find(|(candidate, _)| candidate == name)
                    .map(|(_, value)| value.as_str())
                    .ok_or_else(|| RelayRequestError::InvalidHeader(name.to_owned()))?;
                normalize_field_value(value)
            }
        };
        base.push('"');
        base.push_str(component);
        base.push_str("\": ");
        base.push_str(&value);
        base.push('\n');
    }
    base.push_str("\"@signature-params\": ");
    base.push_str(&parameters);
    let signature = STANDARD.encode(key.signing.sign(base.as_bytes()).to_bytes());

    let mut headers = vec![
        ("content-digest".to_owned(), digest),
        ("trogon-connection-context".to_owned(), context),
        ("accept-encoding".to_owned(), "identity".to_owned()),
        ("content-type".to_owned(), fetch.content_type.clone()),
    ];
    headers.extend(extra_headers);
    headers.push(("signature-input".to_owned(), format!("connection={parameters}")));
    headers.push(("signature".to_owned(), format!("connection=:{signature}:")));
    Ok(SignedRelayRequest {
        method: fetch.method.clone(),
        url,
        headers,
        body: fetch.body.clone(),
    })
}

fn is_supported_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS")
}

fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_reserved_header(name: &str) -> bool {
    matches!(
        name,
        "content-digest"
            | "trogon-connection-context"
            | "accept-encoding"
            | "content-type"
            | "signature"
            | "signature-input"
            | "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
    )
}

fn normalize_field_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
