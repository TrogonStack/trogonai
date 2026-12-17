//! Single-purpose random values of the sign-in flow. None of them prints through `Debug`.

use std::fmt;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::config::ClientSecret;
use super::constants::{BINDING_CONTEXT, COOKIE_TAG_BYTES, ENTROPY_BYTES, SESSION_TAG_BYTES};

/// 256 random bits, base64url encoded without padding.
#[derive(Clone, PartialEq, Eq)]
struct Opaque(String);

impl Opaque {
    fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0_u8; ENTROPY_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    /// Accepts only the canonical encoding of exactly 256 bits.
    fn parse(raw: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
        (bytes.len() == ENTROPY_BYTES && URL_SAFE_NO_PAD.encode(&bytes) == raw).then(|| Self(raw.to_owned()))
    }

    /// The KV key a value is stored under, so the value itself is never persisted.
    fn storage_key(&self) -> String {
        hex::encode(Sha256::digest(self.0.as_bytes()))
    }
}

macro_rules! opaque {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name(Opaque);

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }

        impl $name {
            pub(crate) fn generate() -> Result<Self, getrandom::Error> {
                Opaque::generate().map(Self)
            }

            pub(crate) fn parse(raw: &str) -> Option<Self> {
                Opaque::parse(raw).map(Self)
            }

            pub(crate) fn expose(&self) -> &str {
                &self.0.0
            }
        }
    };
}

opaque!(
    /// The OAuth `state`; its digest keys the pending transaction.
    OAuthState
);
opaque!(
    /// The OIDC nonce the ID token must echo.
    Nonce
);
opaque!(
    /// The PKCE code verifier, kept server-side.
    CodeVerifier
);
opaque!(
    /// The random value in the transaction cookie that ties a callback to the browser that started it.
    BrowserBinding
);
opaque!(
    /// The opaque browser session id carried in the session cookie.
    SessionId
);

impl OAuthState {
    pub(crate) fn storage_key(&self) -> String {
        self.0.storage_key()
    }

    /// A short non-secret tag of the state, safe to put in a cookie name.
    pub(crate) fn cookie_tag(&self) -> String {
        hex::encode(&Sha256::digest(self.expose().as_bytes())[..COOKIE_TAG_BYTES])
    }
}

impl SessionId {
    /// The cookie value.
    pub fn as_str(&self) -> &str {
        self.expose()
    }

    pub(crate) fn storage_key(&self) -> String {
        self.0.storage_key()
    }

    /// A short non-secret tag of the session. A page shows one identity, so it echoes this tag to make the
    /// gateway refuse its requests once another tab has signed the browser in as someone else.
    pub fn tag(&self) -> String {
        hex::encode(&Sha256::digest(self.expose().as_bytes())[..SESSION_TAG_BYTES])
    }
}

impl Nonce {
    pub(crate) fn matches(&self, presented: &str) -> bool {
        self.expose().as_bytes().ct_eq(presented.as_bytes()).into()
    }
}

/// The S256 transform of a [`CodeVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeChallenge(String);

impl CodeChallenge {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl CodeVerifier {
    pub(crate) fn challenge(&self) -> CodeChallenge {
        CodeChallenge(URL_SAFE_NO_PAD.encode(Sha256::digest(self.expose().as_bytes())))
    }
}

/// Keys the digest of a [`BrowserBinding`], so the stored transaction alone cannot reproduce the cookie check.
#[derive(Clone)]
pub(crate) struct BindingKey(Hmac<Sha256>);

impl BindingKey {
    pub(crate) fn new(secret: &ClientSecret) -> Option<Self> {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.expose().as_bytes()).ok()?;
        mac.update(BINDING_CONTEXT);
        Some(Self(mac))
    }

    pub(crate) fn digest(&self, binding: &BrowserBinding) -> Vec<u8> {
        let mut mac = self.0.clone();
        mac.update(binding.expose().as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    pub(crate) fn verify(&self, binding: &BrowserBinding, digest: &[u8]) -> bool {
        let mut mac = self.0.clone();
        mac.update(binding.expose().as_bytes());
        mac.verify_slice(digest).is_ok()
    }
}
