/// TLS trust scoped to the issuer's discovery and JWKS requests.
#[derive(Debug, Clone, Default)]
pub struct OidcRoots {
    certificates: Vec<reqwest::Certificate>,
    exclude_builtin: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum OidcRootsError {
    #[error("the OIDC issuer CA bundle is not valid PEM")]
    Pem(#[source] reqwest::Error),
    #[error("the OIDC issuer CA bundle holds no PEM certificates")]
    Empty,
}

impl OidcRoots {
    /// Trust the supplied certificates alongside the bundled public roots.
    pub fn from_pem(pem: &[u8]) -> Result<Self, OidcRootsError> {
        let certificates = reqwest::Certificate::from_pem_bundle(pem).map_err(OidcRootsError::Pem)?;
        if certificates.is_empty() {
            return Err(OidcRootsError::Empty);
        }
        Ok(Self {
            certificates,
            exclude_builtin: false,
        })
    }

    /// Trust only the supplied certificates for this issuer.
    pub fn only_from_pem(pem: &[u8]) -> Result<Self, OidcRootsError> {
        Ok(Self {
            exclude_builtin: true,
            ..Self::from_pem(pem)?
        })
    }

    /// Makes `builder` accept a server certificate these roots issued.
    pub fn trusted_by(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        let builder = if self.exclude_builtin {
            builder.tls_built_in_root_certs(false)
        } else {
            builder
        };
        self.certificates
            .iter()
            .cloned()
            .fold(builder, reqwest::ClientBuilder::add_root_certificate)
    }
}
