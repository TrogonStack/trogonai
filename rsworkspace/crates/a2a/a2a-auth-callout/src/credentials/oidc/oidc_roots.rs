/// Certificates that verify an OIDC issuer in addition to the bundled public roots.
#[derive(Debug, Clone, Default)]
pub struct OidcRoots(Vec<reqwest::Certificate>);

#[derive(Debug, thiserror::Error)]
pub enum OidcRootsError {
    #[error("the OIDC issuer CA bundle is not valid PEM")]
    Pem(#[source] reqwest::Error),
    #[error("the OIDC issuer CA bundle holds no PEM certificates")]
    Empty,
}

impl OidcRoots {
    pub fn from_pem(pem: &[u8]) -> Result<Self, OidcRootsError> {
        let certificates = reqwest::Certificate::from_pem_bundle(pem).map_err(OidcRootsError::Pem)?;
        if certificates.is_empty() {
            return Err(OidcRootsError::Empty);
        }
        Ok(Self(certificates))
    }

    /// Makes `builder` accept a server certificate these roots issued.
    pub fn trusted_by(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        self.0
            .iter()
            .cloned()
            .fold(builder, reqwest::ClientBuilder::add_root_certificate)
    }
}
