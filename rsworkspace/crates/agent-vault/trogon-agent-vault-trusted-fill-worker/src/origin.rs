//! Exact origin matching: scheme, host and port.

use std::fmt;

use url::{Host, Url};

/// Why an origin was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OriginError {
    #[error("'{0}' is not an http or https origin")]
    NotAnOrigin(String),
    #[error("the allowed origin's host '{origin}' is not the website '{website}'")]
    WebsiteMismatch { origin: String, website: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

impl Scheme {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// A web origin in canonical form. Two spellings of one origin are equal:
/// letter case, a default port written out, IDN versus punycode, and a
/// trailing dot on the host all normalize away. A host that merely ends in
/// another host, or a URL whose user-info names another host, does not match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    scheme: Scheme,
    host: Host<String>,
    port: u16,
}

fn strip_trailing_dot(host: Host<String>) -> Host<String> {
    match host {
        Host::Domain(domain) => Host::Domain(domain.trim_end_matches('.').to_owned()),
        other => other,
    }
}

impl Origin {
    /// The origin of the page at `url`, or `None` for a URL that has none an
    /// http(s) origin (`about:blank`, `data:`, `blob:`, `chrome-error:`).
    pub fn of_page(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let scheme = match url.scheme() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => return None,
        };
        let host = strip_trailing_dot(url.host()?.to_owned());
        Some(Self {
            scheme,
            host,
            port: url.port_or_known_default()?,
        })
    }

    /// The origin a login may be used on: `https://<website>` when `explicit`
    /// is `None`, otherwise `explicit`, whose host must be the website.
    pub fn allowed(website: &str, explicit: Option<&str>) -> Result<Self, OriginError> {
        let default = format!("https://{website}");
        let raw = explicit.filter(|raw| !raw.is_empty());
        let origin = Self::parse_origin(raw.unwrap_or(&default))?;
        let site = Self::parse_origin(&default)?;
        if origin.host != site.host {
            return Err(OriginError::WebsiteMismatch {
                origin: origin.host.to_string(),
                website: website.to_owned(),
            });
        }
        Ok(origin)
    }

    /// The origin `raw` names, which must be a bare http(s) origin. Used where
    /// the request names the origin and there is no website to derive it from.
    pub fn exact(raw: &str) -> Result<Self, OriginError> {
        Self::parse_origin(raw)
    }

    /// A bare origin: no user-info, path, query or fragment.
    fn parse_origin(raw: &str) -> Result<Self, OriginError> {
        let bad = || OriginError::NotAnOrigin(raw.to_owned());
        let url = Url::parse(raw).map_err(|_| bad())?;
        let bare = url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none();
        if !bare {
            return Err(bad());
        }
        Self::of_page(raw).ok_or_else(bad)
    }

    /// Whether `url` is a page on this origin.
    pub fn matches_page(&self, url: &str) -> bool {
        Self::of_page(url).is_some_and(|page| page == *self)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}:{}", self.scheme.as_str(), self.host, self.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(raw: &str) -> Origin {
        Origin::allowed("example.com", Some(raw)).unwrap()
    }

    #[test]
    fn the_default_origin_is_https_on_the_website() {
        let origin = Origin::allowed("example.com", None).unwrap();
        assert!(origin.matches_page("https://example.com/login"));
        assert!(origin.matches_page("https://example.com:443/login?next=%2F#top"));
        assert!(!origin.matches_page("http://example.com/login"));
    }

    #[test]
    fn a_different_scheme_does_not_match() {
        let origin = allowed("https://example.com");
        assert!(!origin.matches_page("http://example.com/"));
        assert!(!origin.matches_page("ftp://example.com/"));
        assert!(!allowed("http://example.com").matches_page("https://example.com/"));
    }

    #[test]
    fn a_different_host_does_not_match() {
        let origin = allowed("https://example.com");
        assert!(!origin.matches_page("https://evil.com/"));
        assert!(!origin.matches_page("https://www.example.com/"));
        assert!(!origin.matches_page("https://example.com.evil.com/"));
        assert!(!origin.matches_page("https://notexample.com/"));
        assert!(!origin.matches_page("https://example.com@evil.com/"));
        assert!(!origin.matches_page("https://evil.com/?https://example.com/"));
    }

    #[test]
    fn a_different_port_does_not_match() {
        let origin = allowed("https://example.com");
        assert!(!origin.matches_page("https://example.com:8443/"));
        assert!(!origin.matches_page("https://example.com:444/"));
        assert!(allowed("https://example.com:8443").matches_page("https://example.com:8443/x"));
        assert!(!allowed("https://example.com:8443").matches_page("https://example.com/"));
    }

    #[test]
    fn a_default_port_written_out_matches() {
        assert!(allowed("https://example.com:443").matches_page("https://example.com/"));
        assert!(allowed("http://example.com:80").matches_page("http://example.com/"));
        assert!(!allowed("http://example.com:80").matches_page("https://example.com:80/"));
    }

    #[test]
    fn letter_case_does_not_matter() {
        let origin = Origin::allowed("Example.COM", Some("HTTPS://EXAMPLE.com")).unwrap();
        assert!(origin.matches_page("https://example.COM/Login"));
    }

    #[test]
    fn punycode_and_unicode_hosts_are_one_origin() {
        let origin = Origin::allowed("xn--bcher-kva.example", None).unwrap();
        assert!(origin.matches_page("https://b\u{fc}cher.example/"));
        assert!(origin.matches_page("https://XN--BCHER-KVA.example/"));
        let unicode = Origin::allowed("b\u{fc}cher.example", None).unwrap();
        assert!(unicode.matches_page("https://xn--bcher-kva.example/"));
        assert!(!origin.matches_page("https://xn--bcher-kvb.example/"));
    }

    #[test]
    fn a_trailing_dot_is_the_same_host() {
        let origin = allowed("https://example.com");
        assert!(origin.matches_page("https://example.com./login"));
        assert!(
            Origin::allowed("example.com.", None)
                .unwrap()
                .matches_page("https://example.com/")
        );
    }

    #[test]
    fn a_page_without_an_origin_never_matches() {
        let origin = allowed("https://example.com");
        for url in [
            "about:blank",
            "data:text/html,<p>x</p>",
            "blob:https://example.com/1",
            "chrome-error://chromewebdata/",
            "not a url",
            "",
        ] {
            assert!(!origin.matches_page(url), "{url}");
        }
    }

    #[test]
    fn an_ip_literal_matches_only_itself() {
        let origin = Origin::allowed("127.0.0.1", Some("http://127.0.0.1:8080")).unwrap();
        assert!(origin.matches_page("http://127.0.0.1:8080/login"));
        assert!(!origin.matches_page("http://127.0.0.2:8080/login"));
        assert!(!origin.matches_page("http://localhost:8080/login"));
    }

    #[test]
    fn an_allowed_origin_must_be_bare_and_name_the_website() {
        for raw in [
            "https://example.com/login",
            "https://u:p@example.com",
            "https://example.com?x=1",
            "example.com",
            "ftp://example.com",
        ] {
            assert!(
                matches!(
                    Origin::allowed("example.com", Some(raw)),
                    Err(OriginError::NotAnOrigin(_))
                ),
                "{raw}"
            );
        }
        assert!(matches!(
            Origin::allowed("example.com", Some("https://evil.com")),
            Err(OriginError::WebsiteMismatch { .. })
        ));
        assert!(Origin::allowed("example.com", Some("")).is_ok());
    }
}
