/// A JWS signature algorithm (RFC 7518) a signing key can serve. ES256 is
/// the one every grant receiver surveyed accepts; others join only when a
/// receiver needs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JwsAlgorithm {
    /// ECDSA over P-256 with SHA-256, as the 64-byte `r || s` JWS encoding.
    Es256,
}

impl JwsAlgorithm {
    /// The `alg` header value.
    pub fn name(self) -> &'static str {
        match self {
            Self::Es256 => "ES256",
        }
    }

    /// The exact length of a JWS signature this algorithm produces.
    pub fn signature_len(self) -> usize {
        match self {
            Self::Es256 => 64,
        }
    }
}
