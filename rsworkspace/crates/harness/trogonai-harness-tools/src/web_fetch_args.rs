//! What a `web_fetch` call has to say before anything is fetched.

use trogonai_harness_contracts::ToolError;

use crate::fs::{Fields, UnknownField};
use crate::url_policy::{UrlRejectionError, ValidatedUrl, normalize};

mod constants;
pub use constants::WEB_FETCH_RISK;

/// A `web_fetch` call whose URL has been through the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebFetchInput {
    url: ValidatedUrl,
}

impl WebFetchInput {
    /// Reads a `web_fetch` call, refusing anything that must not be fetched.
    ///
    /// Surrounding whitespace is taken off before the policy sees the URL: a
    /// model that wrapped a line is asking for the URL it wrote, not for a
    /// different one, and the policy is not the place to be lenient about it.
    pub fn decode(arguments: &serde_json::Value) -> Result<Self, ToolError> {
        let fields = Fields::of("web_fetch", arguments)?;
        fields.only(&["url"], UnknownField::NotAllowed)?;
        let requested = fields.required_string("url")?;

        let trimmed = requested.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'));
        let url = normalize(trimmed).map_err(|rejection| ToolError::InvalidArguments(refusal(rejection).to_owned()))?;
        Ok(Self { url })
    }

    /// The URL this call will fetch.
    #[must_use]
    pub const fn url(&self) -> &ValidatedUrl {
        &self.url
    }
}

/// What the model is told about a URL the policy would not take.
///
/// The wording is deliberately coarse where the reason is about reachability:
/// a model that learns which hostnames resolve to a private address has been
/// handed a scanner, so every such answer is the same sentence.
const fn refusal(rejection: UrlRejectionError) -> &'static str {
    match rejection {
        UrlRejectionError::EmptyUrl => "web_fetch field \"url\" must not be empty",
        UrlRejectionError::UrlTooLong => "web_fetch field \"url\" must be at most 2000 bytes",
        UrlRejectionError::UnsupportedScheme => "web_fetch url must start with http:// or https://",
        UrlRejectionError::MissingHost => "web_fetch url must include a host",
        UrlRejectionError::CredentialedUrl => "web_fetch refuses credential-bearing URLs",
        UrlRejectionError::NonPublicAddress | UrlRejectionError::SingleLabelHost => {
            "web_fetch only fetches known public HTTP(S) URLs"
        }
        UrlRejectionError::MalformedPercentEncoding
        | UrlRejectionError::PercentEncodedHost
        | UrlRejectionError::UnicodeHost
        | UrlRejectionError::ControlByte
        | UrlRejectionError::InvalidPort
        | UrlRejectionError::InvalidIpv4
        | UrlRejectionError::ScopeIdRejected
        | UrlRejectionError::MalformedHost
        | UrlRejectionError::MalformedLocation
        | UrlRejectionError::PortChanged
        | UrlRejectionError::ProtocolChanged
        | UrlRejectionError::RequestTargetWhitespace => "web_fetch url is malformed",
    }
}

#[cfg(test)]
mod tests;
