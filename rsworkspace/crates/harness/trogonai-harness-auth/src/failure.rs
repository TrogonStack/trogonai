//! What a person is told when a credential stops answering.
//!
//! Nothing here holds a token. What it holds is which source failed, which is
//! what tells a person where to go and fix it.

use std::fmt::Write as _;

use trogonai_harness_types::{CredentialSource, HttpStatus};

use crate::credential_types::source_label;

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// Whether a renewal is asked for or only taken when it is due.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CredentialRefreshMode {
    /// Renew only a credential that is past its deadline.
    #[default]
    IfNeeded,
    /// Renew whatever is there.
    Force,
}

impl CredentialRefreshMode {
    /// The name a trace line calls this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::IfNeeded => "if_needed",
            Self::Force => "force",
        }
    }
}

/// Why a credential stopped answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// Renewing it did not come back with a token.
    CredentialRefreshFailed,
    /// The gateway refused a request made with it.
    HttpUnauthorized,
}

impl FailureReason {
    /// The name this reason is reported under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CredentialRefreshFailed => "credential_refresh_failed",
            Self::HttpUnauthorized => "http_unauthorized",
        }
    }

    /// What a person is told happened.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::CredentialRefreshFailed => "credential refresh failed",
            Self::HttpUnauthorized => "authentication failed",
        }
    }
}

/// A credential that stopped answering, and what came of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureSnapshot {
    /// The credential that failed.
    source: CredentialSource,
    /// Why it failed.
    reason: FailureReason,
    /// The status the refusal came back with, when it came off a response.
    http_status: Option<HttpStatus>,
}

impl FailureSnapshot {
    /// A renewal that did not produce a token.
    #[must_use]
    pub const fn refresh_failed(source: CredentialSource) -> Self {
        Self {
            source,
            reason: FailureReason::CredentialRefreshFailed,
            http_status: None,
        }
    }

    /// A refusal, when the response was one.
    ///
    /// Only an unauthorized response is a credential failing. Anything else is
    /// the request failing, which is reported by whoever made it, and a refusal
    /// that arrived while nothing was signed in names no credential to blame.
    #[must_use]
    pub fn from_http(status: HttpStatus, source: Option<CredentialSource>) -> Option<Self> {
        if status.code() != 401 {
            return None;
        }
        Some(Self {
            source: source?,
            reason: FailureReason::HttpUnauthorized,
            http_status: Some(status),
        })
    }

    /// The credential that failed.
    #[must_use]
    pub const fn source(&self) -> CredentialSource {
        self.source
    }

    /// Why it failed.
    #[must_use]
    pub const fn reason(&self) -> FailureReason {
        self.reason
    }

    /// The status the refusal came back with, when it came off a response.
    #[must_use]
    pub const fn http_status(&self) -> Option<HttpStatus> {
        self.http_status
    }

    /// What a person is told, carrying no detail from the response body.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        write!(out, "{} {}", source_label(self.source), self.reason.sentence()).expect(WRITE_CANNOT_FAIL);
        if let Some(status) = self.http_status {
            write!(out, " · HTTP {status}").expect(WRITE_CANNOT_FAIL);
        }
        out
    }

    /// The same facts for a caller reading them rather than a person.
    #[must_use]
    pub fn render_json(&self) -> String {
        let mut out = String::from("{\"source\":");
        out.push_str(&encode_json_string(source_label(self.source)));
        out.push_str(",\"reason\":");
        out.push_str(&encode_json_string(self.reason.label()));
        if let Some(status) = self.http_status {
            write!(out, ",\"http_status\":{}", status.code()).expect(WRITE_CANNOT_FAIL);
        }
        out.push('}');
        out
    }
}

/// One JSON string, quoted and escaped.
fn encode_json_string(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

#[cfg(test)]
mod tests;
