//! Endpoint and model contract for Google `generateContent` on Vertex AI.
//!
//! This is a contract, not a route. No admission path accepts
//! `PROVIDER_PROTOCOL_GOOGLE_GENERATE_CONTENT`. No credential is qualified for
//! the regional URL below: an OAuth access token expires while static custody is
//! fenced to its first version, and Google documents a static API key on a
//! project URL only for the global host. No project, location or model is
//! reviewed. The request body, response decoding and stream
//! completion rules are not defined here, and the public Gemini driver in
//! [`super::google`] does not stand in for them.

mod constants;

use std::fmt;

use axum::http::Uri;
use axum::http::uri::InvalidUri;

use constants::{GLOBAL_HOST, GLOBAL_LOCATION};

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

/// A name shaped like a Gemini model of the `google` publisher. Whether the model
/// exists is not checked, and only the `-latest` alias form is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelId(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a Vertex AI model for generateContent is a gemini- model name that does not end in -latest")]
pub struct ModelIdError;

impl ModelId {
    pub fn parse(value: &str) -> Result<Self, ModelIdError> {
        super::google::valid_model(value)
            .then(|| Self(value.to_owned()))
            .ok_or(ModelIdError)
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

#[cfg(test)]
mod tests;
