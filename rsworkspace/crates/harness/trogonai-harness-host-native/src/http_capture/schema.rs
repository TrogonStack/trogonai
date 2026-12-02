use std::collections::BTreeMap;
use std::io;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_host::{HttpError, HttpRequest, Redirects};
use trogonai_harness_types::ContentHash;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "snake_case")]
pub(super) enum Payload {
    Json { event: Value },
    Utf8 { text: String },
    Base64 { data: String },
}

/// The record format; version 2 replaced the `scrubbed` flag with [`Redaction`].
pub(super) const SCHEMA_VERSION: u32 = 2;

/// Headers that carry credentials. The recorder never writes their values.
const CREDENTIAL_HEADERS: [&str; 5] = ["authorization", "proxy-authorization", "x-api-key", "api-key", "cookie"];

/// How much private data a record has had removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Redaction {
    /// Live capture: credential headers hashed, everything else as sent.
    Credentials,
    /// Fixture export: the full [`super::ScrubPolicy`] has run.
    Fixture,
}

/// Replaces credential header values with a short digest so requests stay
/// correlatable without the secret ever reaching the capture file.
fn redact_credentials(headers: &mut BTreeMap<String, String>) {
    for (name, value) in headers.iter_mut() {
        if CREDENTIAL_HEADERS
            .iter()
            .any(|header| name.eq_ignore_ascii_case(header))
        {
            let digest = ContentHash::of(value.as_bytes()).to_string();
            *value = format!("sha256:{}", &digest[..12]);
        }
    }
}

impl Payload {
    pub fn new(bytes: &[u8]) -> Self {
        if let Ok(text) = std::str::from_utf8(bytes) {
            // Noncanonical JSON stays UTF-8 because whitespace and numeric
            // spelling are part of the bytes the transport delivered.
            if let Ok(event) = serde_json::from_str::<Value>(text)
                && serde_json::to_vec(&event).is_ok_and(|encoded| encoded == bytes)
            {
                return Self::Json { event };
            }
            Self::Utf8 { text: text.to_owned() }
        } else {
            Self::Base64 {
                data: trogonai_harness_text::base64::encode(bytes),
            }
        }
    }

    pub fn bytes(&self) -> io::Result<Bytes> {
        Ok(match self {
            Self::Json { event } => Bytes::from(serde_json::to_vec(event).map_err(io::Error::other)?),
            Self::Utf8 { text } => Bytes::copy_from_slice(text.as_bytes()),
            Self::Base64 { data } => trogonai_harness_text::base64::decode(data)
                .map(Bytes::from)
                .map_err(io::Error::other)?,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Failure {
    Transport { message: String, possibly_delivered: bool },
    Timeout,
    StreamStalled,
    Cancelled,
    InvalidRequest { message: String },
}

impl From<HttpError> for Failure {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Transport {
                message,
                possibly_delivered,
            } => Self::Transport {
                message,
                possibly_delivered,
            },
            HttpError::Timeout => Self::Timeout,
            HttpError::StreamStalled => Self::StreamStalled,
            HttpError::Cancelled => Self::Cancelled,
            HttpError::InvalidRequest(message) => Self::InvalidRequest { message },
        }
    }
}

impl From<Failure> for HttpError {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Transport {
                message,
                possibly_delivered,
            } => Self::Transport {
                message,
                possibly_delivered,
            },
            Failure::Timeout => Self::Timeout,
            Failure::StreamStalled => Self::StreamStalled,
            Failure::Cancelled => Self::Cancelled,
            Failure::InvalidRequest { message } => Self::InvalidRequest(message),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Event {
    Request {
        method: String,
        path: String,
        headers: BTreeMap<String, String>,
        redirects: bool,
        body_present: bool,
        payload: Payload,
    },
    Response {
        status: u16,
        headers: BTreeMap<String, String>,
    },
    Chunk {
        payload: Payload,
    },
    RequestError {
        error: Failure,
    },
    BodyError {
        error: Failure,
    },
    End,
    Cancelled,
}

impl Event {
    /// The recorded form of a request, with credential headers hashed.
    pub fn request(request: &HttpRequest) -> Self {
        let mut headers = request.headers.clone();
        redact_credentials(&mut headers);
        Self::Request {
            method: request.method.as_str().to_owned(),
            path: request.url.clone(),
            headers,
            redirects: request.redirects == Redirects::Followed,
            body_present: request.body.is_some(),
            payload: Payload::new(request.body.as_deref().unwrap_or_default()),
        }
    }

    pub fn payload_bytes(&self) -> io::Result<usize> {
        match self {
            Self::Request { payload, .. } | Self::Chunk { payload } => Ok(payload.bytes()?.len()),
            _ => Ok(0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Record {
    pub schema_version: u32,
    pub sequence: u64,
    pub observed_unix_ns: u64,
    pub elapsed_ns: u64,
    pub direction: String,
    pub transport: String,
    pub request_index: u64,
    pub payload_bytes: usize,
    pub redaction: Redaction,
    #[serde(flatten)]
    pub event: Event,
}
