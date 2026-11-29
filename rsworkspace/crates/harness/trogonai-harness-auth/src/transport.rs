//! The seam an OAuth request leaves the process through.
//!
//! Nothing here knows HTTP. The flow in [`crate::oauth`] decides what to ask
//! for, and a host decides how asking is done, which is what lets the WASM core
//! and the native CLI share one flow.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_types::Credential;

use crate::secret::SecretBytes;

/// How a request is sent.
///
/// The body format is part of the method because it determines the
/// `content-type` header at every transport adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Reads a document.
    Get,
    /// Posts `application/x-www-form-urlencoded` bytes.
    PostForm,
    /// Posts `application/json` bytes.
    PostJson,
}

/// The authorization value a request carries.
///
/// Bearer credentials remain typed so ordinary callers cannot forget the
/// scheme or accidentally pass an unrelated string. [`Self::Preformatted`] is
/// the escape hatch required by OAuth endpoints whose scheme and complete
/// value have already been constructed.
#[derive(Clone, Copy)]
pub enum Authorization<'a> {
    /// A validated credential to format as a Bearer authorization value.
    Bearer(&'a Credential),
    /// A complete authorization value, including its scheme.
    Preformatted(&'a str),
}

impl fmt::Debug for Authorization<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bearer(credential) => formatter.debug_tuple("Bearer").field(credential).finish(),
            Self::Preformatted(_) => formatter.write_str("Preformatted(<redacted>)"),
        }
    }
}

/// One request, as the flow describes it.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// How to send it.
    pub method: Method,
    /// Where to send it.
    pub url: &'a str,
    /// The form body, for a post.
    pub payload: Option<&'a str>,
    /// The authorization value for an endpoint that requires one.
    pub authorization: Option<Authorization<'a>>,
    /// How long the caller will wait before giving up.
    ///
    /// The flag is gone because dropping the future is how a caller gives up here, and the
    /// deadline is a duration rather than an instant for the reason
    /// `trogonai_harness_contracts::RequestOptions` gives for its own: an instant captured
    /// while the request is being described starts counting before it is sent, and `Instant`
    /// does not exist under `wasm32`.
    pub deadline: Option<Duration>,
}

/// Whether the far end accepted the request.
///
/// Not a status code. What the flow does next depends only on this, plus the
/// body: a rejection carries an OAuth error code that says whether to keep
/// polling, and every other detail of the response belongs to the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// The far end answered, and the answer is the body.
    Accepted,
    /// The far end refused, and the body says why.
    Rejected,
}

/// What came back.
#[derive(Debug)]
pub struct Response {
    disposition: Disposition,
    body: SecretBytes,
}

impl Response {
    /// An answer.
    #[must_use]
    pub const fn accepted(body: SecretBytes) -> Self {
        Self {
            disposition: Disposition::Accepted,
            body,
        }
    }

    /// A refusal, whose body says which one.
    #[must_use]
    pub const fn rejected(body: SecretBytes) -> Self {
        Self {
            disposition: Disposition::Rejected,
            body,
        }
    }

    /// Whether the far end accepted the request.
    #[must_use]
    pub const fn disposition(&self) -> Disposition {
        self.disposition
    }

    /// The body, to read without taking it.
    #[must_use]
    pub const fn body(&self) -> &SecretBytes {
        &self.body
    }

    /// Takes the body, which a response can be asked for exactly once.
    #[must_use]
    pub fn into_body(self) -> SecretBytes {
        self.body
    }
}

/// Why a request never produced a response.
///
/// Naming the first one separately is what lets a caller tell "this build cannot sign in" from
/// "signing in did not work just now".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// This host has no way to send an OAuth request.
    #[error("this host has no OAuth transport")]
    Unavailable,
    /// The request was sent and something went wrong, including running past
    /// the deadline the caller set.
    #[error("the OAuth request failed: {0}")]
    Failed(String),
}

/// Whoever can put an OAuth request on the wire.
#[async_trait]
pub trait OAuthTransport: Send + Sync {
    /// Sends one request and waits for the whole response.
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError>;
}

/// A transport for a host that has none.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOAuthTransport;

#[async_trait]
impl OAuthTransport for NoOAuthTransport {
    async fn execute(&self, _request: Request<'_>) -> Result<Response, TransportError> {
        Err(TransportError::Unavailable)
    }
}

#[cfg(test)]
mod tests;
