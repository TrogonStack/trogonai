//! The page origin a trusted fill may type on.

use std::fmt;

use super::names::{Website, WebsiteError};
use super::text::{TextFieldError, bounded_text};
use crate::constants::ORIGIN_MAX_LEN;

/// Why an origin was refused. The refusal never echoes more than the caller
/// sent, and it is never a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OriginError {
    #[error(transparent)]
    Text(#[from] TextFieldError),
    #[error("origin '{raw}' is not a bare scheme://host[:port]")]
    NotAnOrigin { raw: String },
    #[error("origin '{raw}' must use https; http is only for localhost")]
    InsecureScheme { raw: String },
    #[error(transparent)]
    Host(#[from] WebsiteError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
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

    const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// A web origin in canonical form, such as `https://shop.example.com` or
/// `http://localhost:3000`: lower-case scheme and host, a default port left
/// out, and no user-info, path, query or fragment. Two spellings of one origin
/// are one origin. Plain http is refused except for localhost-style hosts
/// (`localhost`, `*.localhost`, `127.0.0.1`, `[::1]`) used in development.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Origin(String);

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "[::1]"
}

impl Origin {
    pub fn parse(raw: impl Into<String>) -> Result<Self, OriginError> {
        let raw = bounded_text("origin", raw, ORIGIN_MAX_LEN)?;
        let not_an_origin = || OriginError::NotAnOrigin { raw: raw.clone() };
        let (scheme, rest) = raw.split_once("://").ok_or_else(not_an_origin)?;
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => return Err(not_an_origin()),
        };
        if rest.is_empty() || rest.contains(['/', '?', '#', '@', '\\']) || rest.chars().any(char::is_whitespace) {
            return Err(not_an_origin());
        }
        let (host, port) = if let Some(after) = rest.strip_prefix("[::1]") {
            match after.strip_prefix(':') {
                Some(port) => ("[::1]".to_owned(), Some(port)),
                None if after.is_empty() => ("[::1]".to_owned(), None),
                None => return Err(not_an_origin()),
            }
        } else {
            match rest.split_once(':') {
                Some((host, port)) => (Website::parse(host)?.as_str().to_owned(), Some(port)),
                None => (Website::parse(rest)?.as_str().to_owned(), None),
            }
        };
        let port = match port {
            None => None,
            Some(digits) => {
                if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                    return Err(not_an_origin());
                }
                match digits.parse::<u16>() {
                    Ok(0) | Err(_) => return Err(not_an_origin()),
                    Ok(port) => Some(port),
                }
            }
        };
        if scheme == Scheme::Http && !is_loopback(&host) {
            return Err(OriginError::InsecureScheme { raw });
        }
        let canonical = match port.filter(|port| *port != scheme.default_port()) {
            Some(port) => format!("{}://{host}:{port}", scheme.as_str()),
            None => format!("{}://{host}", scheme.as_str()),
        };
        Ok(Self(canonical))
    }

    /// The origin a login is used on: `https://<website>`.
    pub fn of_website(website: &Website) -> Self {
        Self(format!("https://{website}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
