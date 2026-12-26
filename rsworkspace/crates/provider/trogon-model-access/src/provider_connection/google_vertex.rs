//! Exact wire boundary for the reviewed staging Google Vertex `generateContent` route.
//!
//! Vertex is intentionally separate from the public Gemini driver. The route
//! pins one regional project, one model and OAuth bearer presentation. It uses
//! a finite JSON response because the managed Session grant exposes text only
//! after the complete response has been checked.

mod constants;

use std::fmt;

use axum::http::Uri;
use axum::http::uri::InvalidUri;
use serde::{Deserialize, Serialize};
use trogonai_harness_gateway::PRIMARY_MAX_OUTPUT_TOKENS;

use constants::{GLOBAL_HOST, GLOBAL_LOCATION};

pub const PROJECT: &str = "straw-hat-platform-staging";
pub const LOCATION: &str = "us-central1";
pub const MODEL: &str = "gemini-2.5-flash";

pub const BASE_URL: &str = "https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectId(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a Google Cloud project id is 6 to 30 lowercase letters, digits or hyphens, starts with a letter and does not end with a hyphen"
)]
pub struct ProjectIdError;

impl ProjectId {
    /// Project numbers and legacy domain-scoped ids are refused.
    pub fn parse(value: &str) -> Result<Self, ProjectIdError> {
        let valid = (6..=30).contains(&value.len())
            && value.starts_with(|first: char| first.is_ascii_lowercase())
            && !value.ends_with('-')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        valid.then(|| Self(value.to_owned())).ok_or(ProjectIdError)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The global location or a name shaped like a region. Whether the region exists
/// is not checked. The `us` and `eu` multi-regions use another host shape and are
/// refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a Vertex AI location is global or a region such as us-central1")]
pub struct LocationError;

impl Location {
    pub fn parse(value: &str) -> Result<Self, LocationError> {
        let region = || {
            let (area, zone) = value.split_once('-')?;
            let direction = zone.trim_end_matches(|last: char| last.is_ascii_digit());
            let lowercase = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase());
            (lowercase(area) && lowercase(direction) && direction.len() < zone.len()).then_some(())
        };
        (value == GLOBAL_LOCATION || region().is_some())
            .then(|| Self(value.to_owned()))
            .ok_or(LocationError)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn host(&self) -> String {
        if self.0 == GLOBAL_LOCATION {
            GLOBAL_HOST.to_owned()
        } else {
            format!("{}-{GLOBAL_HOST}", self.0)
        }
    }
}

/// The one model admitted by the reviewed staging route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelId(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the reviewed Vertex model is gemini-2.5-flash")]
pub struct ModelIdError;

impl ModelId {
    pub fn parse(value: &str) -> Result<Self, ModelIdError> {
        (value == MODEL).then(|| Self(value.to_owned())).ok_or(ModelIdError)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The project and location a connection's base URL names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateContentEndpoint {
    project: ProjectId,
    location: Location,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GenerateContentEndpointError {
    #[error(
        "a Vertex AI base URL is https://{{host}}/v1/projects/{{project}}/locations/{{location}}/publishers/google"
    )]
    Shape,
    #[error(transparent)]
    Project(#[from] ProjectIdError),
    #[error(transparent)]
    Location(#[from] LocationError),
    #[error("the Vertex AI host does not serve the location in the path")]
    HostLocationMismatch,
}

impl GenerateContentEndpoint {
    pub fn new(project: ProjectId, location: Location) -> Self {
        Self { project, location }
    }

    /// Accept only the exact form [`Self::base_url`] writes, so one endpoint has
    /// one configuration digest.
    pub fn parse(base_url: &str) -> Result<Self, GenerateContentEndpointError> {
        let (host, path) = base_url
            .strip_prefix("https://")
            .and_then(|rest| rest.split_once('/'))
            .ok_or(GenerateContentEndpointError::Shape)?;
        let ["v1", "projects", project, "locations", location, "publishers", "google"] =
            path.split('/').collect::<Vec<_>>()[..]
        else {
            return Err(GenerateContentEndpointError::Shape);
        };
        let endpoint = Self::new(ProjectId::parse(project)?, Location::parse(location)?);
        if endpoint.location.host() != host {
            return Err(GenerateContentEndpointError::HostLocationMismatch);
        }
        Ok(endpoint)
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn location(&self) -> &Location {
        &self.location
    }

    pub fn base_url(&self) -> String {
        self.to_string()
    }

    /// The finite `generateContent` URL for one model.
    pub fn uri(&self, model: &ModelId) -> Result<Uri, InvalidUri> {
        format!("{self}/models/{}:generateContent", model.as_str()).parse()
    }

    pub fn is_reviewed(&self) -> bool {
        self.project.as_str() == PROJECT && self.location.as_str() == LOCATION
    }
}

impl fmt::Display for GenerateContentEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "https://{}/v1/projects/{}/locations/{}/publishers/google",
            self.location.host(),
            self.project.as_str(),
            self.location.as_str()
        )
    }
}

fn model_uri(base_url: &str, model: &str) -> Option<Uri> {
    let endpoint = GenerateContentEndpoint::parse(base_url).ok()?;
    let model = ModelId::parse(model).ok()?;
    endpoint.is_reviewed().then(|| endpoint.uri(&model).ok()).flatten()
}

pub fn generate_content_uri(base_url: &str, model: &str) -> Option<Uri> {
    model_uri(base_url, model)
}

#[derive(Serialize)]
struct ProbePart<'a> {
    text: &'a str,
}

#[derive(Serialize)]
struct ProbeContent<'a> {
    role: &'static str,
    parts: [ProbePart<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig {
    max_output_tokens: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProbeRequest<'a> {
    contents: [ProbeContent<'a>; 1],
    generation_config: GenerationConfig,
}

pub fn probe_request(max_output_tokens: u8) -> serde_json::Result<Vec<u8>> {
    request_body("Reply with OK.", u64::from(max_output_tokens))
}

pub fn request_body(text: &str, max_output_tokens: u64) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&ProbeRequest {
        contents: [ProbeContent {
            role: "user",
            parts: [ProbePart { text }],
        }],
        generation_config: GenerationConfig { max_output_tokens },
    })
}

#[derive(Deserialize)]
struct ProbeResponse {
    candidates: Vec<Candidate>,
    #[serde(rename = "usageMetadata")]
    usage: Usage,
    #[serde(rename = "modelVersion")]
    model_version: String,
}

#[derive(Deserialize)]
struct Candidate {
    content: CandidateContent,
    #[serde(rename = "finishReason")]
    finish_reason: String,
}

#[derive(Deserialize)]
struct CandidateContent {
    role: String,
    parts: Vec<CandidatePart>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CandidatePart {
    text: String,
    thought: Option<bool>,
    #[serde(rename = "thoughtSignature")]
    _thought_signature: Option<String>,
}

impl CandidatePart {
    fn answer(&self) -> Option<&str> {
        (self.thought != Some(true)).then_some(self.text.as_str())
    }
}

#[derive(Deserialize)]
struct Usage {
    #[serde(rename = "promptTokenCount")]
    prompt_tokens: u32,
    #[serde(rename = "candidatesTokenCount")]
    candidate_tokens: u32,
    #[serde(rename = "thoughtsTokenCount")]
    thoughts_tokens: Option<u32>,
}

fn reports_failure(response: &serde_json::Value) -> bool {
    !response["error"].is_null() || !response["promptFeedback"]["blockReason"].is_null()
}

fn model_version_matches(expected: &str, actual: &str) -> bool {
    actual == expected
        || actual
            .strip_prefix(expected)
            .is_some_and(|suffix| suffix.starts_with('-') && suffix.len() > 1)
}

pub struct Reply {
    pub text: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
}

pub fn verify_probe(bytes: &[u8], expected_model: &str, max_output_tokens: u8) -> bool {
    decode_response(bytes, expected_model, u64::from(max_output_tokens)).is_some()
}

pub fn decode_response(bytes: &[u8], expected_model: &str, max_output_tokens: u64) -> Option<Reply> {
    let document: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if reports_failure(&document)
        || !document["candidates"][0]["content"]["parts"][0].is_object()
        || !document["usageMetadata"].is_object()
        || !document["modelVersion"].is_string()
    {
        return None;
    }
    let response: ProbeResponse = serde_json::from_slice(bytes).ok()?;
    if !model_version_matches(expected_model, &response.model_version) {
        return None;
    }
    let [candidate] = response.candidates.as_slice() else {
        return None;
    };
    let [part] = candidate.content.parts.as_slice() else {
        return None;
    };
    if candidate.content.role != "model" {
        return None;
    }
    let output_tokens = response
        .usage
        .candidate_tokens
        .checked_add(response.usage.thoughts_tokens.unwrap_or(0))?;
    let text = part.answer()?;
    if candidate.finish_reason != "STOP"
        || response.usage.prompt_tokens == 0
        || output_tokens == 0
        || u64::from(output_tokens) > max_output_tokens
        || text.trim().is_empty()
    {
        return None;
    }
    Some(Reply {
        text: text.to_owned(),
        input_tokens: response.usage.prompt_tokens,
        output_tokens,
    })
}

pub fn validate_request(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let Some(contents) = value.get("contents").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let [content] = contents.as_slice() else {
        return false;
    };
    let Some(parts) = content.get("parts").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let [part] = parts.as_slice() else {
        return false;
    };
    let Some(text) = part.get("text").and_then(serde_json::Value::as_str) else {
        return false;
    };
    content.get("role").and_then(serde_json::Value::as_str) == Some("user")
        && !text.trim().is_empty()
        && text.len() <= crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES
        && request_body(text, PRIMARY_MAX_OUTPUT_TOKENS).is_ok_and(|canonical| canonical == bytes)
}

#[cfg(test)]
mod tests;
