use url::Url;

/// An OAuth issuer identifier: HTTPS, no query or fragment, compared as an
/// exact string (RFC 8414 Section 2). Used for this issuer and for the
/// authorization servers a target pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuerUrl(String);

impl IssuerUrl {
    pub fn new(value: impl Into<String>) -> Result<Self, IssuerUrlError> {
        let value = value.into();
        // `Url::parse` trims and normalizes; an identifier compared as an
        // exact string must not depend on that.
        if value.chars().any(char::is_whitespace) {
            return Err(IssuerUrlError);
        }
        let url = Url::parse(&value).map_err(|_| IssuerUrlError)?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(IssuerUrlError);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A document URL under this issuer, as `{issuer}/{path}`.
    pub fn document(&self, path: &str) -> String {
        format!("{}/{path}", self.0.trim_end_matches('/'))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("an issuer identifier is an https URL with no query or fragment")]
pub struct IssuerUrlError;
