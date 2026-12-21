use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use super::{EnrouteEndpoint, EnrouteHookKey};

pub const TEST_NOW: u64 = 1_700_000_000;
pub const TEST_ENDPOINT_URL: &str = "https://example.com/api/enroute/hooks";
pub const TEST_KEY_ID: &str = "poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U";

/// The RFC 9421 `test-key-ed25519` public key, which is the key Enroute's documented test vector uses.
pub const TEST_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAJrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=\n-----END PUBLIC KEY-----\n";

/// The RFC 9421 `test-key-ed25519` private key. It is published in the RFC and signs only test data.
const TEST_PRIVATE_KEY_PKCS8: &str = "MC4CAQAwBQYDK2VwBCIEIJ+DYvh6SEqVTm50DFtMDoQikTmiCqirVv9mWG9qfSnF";

pub const VECTOR_BODY: &[u8] = b"hello";
pub const VECTOR_DIGEST: &str = "sha-256=:LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=:";
pub const VECTOR_INPUT: &str = r#"sig1=("@method" "@authority" "@path" "content-digest");created=1700000000;keyid="poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U""#;
pub const VECTOR_SIGNATURE: &str =
    "sig1=:szerawmIvPHHZZJI/5wM+7a5l9CSpl34E2JgSeQFLfZIrF9MgJ28y7BGGG6sbYQineXZm83p3K3SKMkhu7g6DQ==:";

pub fn test_endpoint() -> EnrouteEndpoint {
    EnrouteEndpoint::new(TEST_ENDPOINT_URL).unwrap()
}

pub fn test_key() -> EnrouteHookKey {
    EnrouteHookKey::new(TEST_PUBLIC_KEY_PEM).unwrap()
}

fn signing_key() -> SigningKey {
    let der = STANDARD.decode(TEST_PRIVATE_KEY_PKCS8).unwrap();
    let seed: [u8; 32] = der[der.len() - 32..].try_into().unwrap();
    SigningKey::from_bytes(&seed)
}

pub fn digest_of(body: &[u8]) -> String {
    format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(body)))
}

pub struct Signed {
    pub content_digest: String,
    pub signature_input: String,
    pub signature: String,
}

/// Signs `body` the way Enroute does for `TEST_ENDPOINT_URL`, with every part overridable by the caller.
pub fn sign(_body: &[u8], created: u64, key_id: &str, components: &str, content_digest: &str) -> Signed {
    let params = format!("({components});created={created};keyid=\"{key_id}\"");
    let base = format!(
        "\"@method\": POST\n\"@authority\": example.com\n\"@path\": /api/enroute/hooks\n\"content-digest\": {content_digest}\n\"@signature-params\": {params}"
    );
    let signature = signing_key().sign(base.as_bytes());
    Signed {
        content_digest: content_digest.to_owned(),
        signature_input: format!("sig1={params}"),
        signature: format!("sig1=:{}:", STANDARD.encode(signature.to_bytes())),
    }
}

pub const REQUIRED_COMPONENTS: &str = r#""@method" "@authority" "@path" "content-digest""#;

pub fn valid_signature(body: &[u8]) -> Signed {
    sign(body, TEST_NOW, TEST_KEY_ID, REQUIRED_COMPONENTS, &digest_of(body))
}
