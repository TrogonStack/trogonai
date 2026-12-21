use std::collections::{BTreeMap, HashSet};

use reqwest::header::{HeaderValue, IF_MATCH};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::BootMode;

use super::constants::{CONTROL_RESPONSE_LIMIT, IDEMPOTENCY_KEY, MAX_LIST_PAGES, MAX_PAGE_TOKEN_LEN, OWNER_LABEL};
use super::model::SandboxWire;
use super::{
    ApiError, CloudApi, CreateRequest, Sandbox, SandboxId, SandboxIdentity, SandboxStatus, json, require_success,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateSandbox<'a> {
    display_name: &'a str,
    image_ref: &'a str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    environment: &'a BTreeMap<String, String>,
    labels: BTreeMap<&'static str, &'a str>,
    resources: Resources,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<Platform>,
    #[serde(skip_serializing_if = "Option::is_none")]
    startup_execution: Option<StartupExecution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    features: Option<CreateFeatures>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Resources {
    cpus: u32,
    memory_mib: u32,
}

/// Docker requires both fields and refuses the create when the account or image cannot run the pair:
/// <https://docs.docker.com/reference/api/sandboxes/legacy/>.
#[derive(Serialize)]
struct Platform {
    os: &'static str,
    architecture: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum StartupExecution {
    RawImage { start: StartupArgv },
}

#[derive(Serialize)]
struct StartupArgv {
    argv: [&'static str; 2],
}

#[derive(Serialize)]
struct CreateFeatures {
    timeouts: TimeoutOptions,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TimeoutOptions {
    timeout: String,
    on_timeout: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandboxPage {
    #[serde(default)]
    sandboxes: Vec<SandboxWire>,
    #[serde(default)]
    next_page_token: String,
}

impl CloudApi {
    pub async fn create(&self, identity: &SandboxIdentity, request: &CreateRequest) -> Result<Sandbox, ApiError> {
        if request.image_ref.is_empty()
            || request.ttl_seconds == Some(0)
            || request.cpus == 0
            || request.memory_mib == 0
        {
            return Err(ApiError::InvalidRequest);
        }
        let body = CreateSandbox {
            display_name: &identity.display_name,
            image_ref: &request.image_ref,
            environment: &request.environment,
            labels: BTreeMap::from([(OWNER_LABEL, identity.fingerprint.as_str())]),
            resources: Resources {
                cpus: request.cpus,
                memory_mib: request.memory_mib,
            },
            platform: request.guest_architecture.map(|architecture| Platform {
                os: "linux",
                architecture: architecture.as_str(),
            }),
            startup_execution: match request.boot_mode {
                BootMode::EntrypointDefault => None,
                BootMode::Bare => Some(StartupExecution::RawImage {
                    start: StartupArgv {
                        argv: ["sleep", "infinity"],
                    },
                }),
            },
            features: request.ttl_seconds.map(|seconds| CreateFeatures {
                timeouts: TimeoutOptions {
                    timeout: format!("{seconds}s"),
                    on_timeout: "delete",
                },
            }),
        };
        let request = self
            .management(Method::POST, &["v1", "sandboxes"])?
            .header(IDEMPOTENCY_KEY, &identity.fingerprint)
            .json(&body);
        let response = self.send_management(request).await?;
        let response = require_success(response)?;
        if !matches!(response.status(), StatusCode::CREATED | StatusCode::ACCEPTED) {
            return Err(ApiError::InvalidResponse);
        }
        let sandbox: SandboxWire = json(response, CONTROL_RESPONSE_LIMIT).await?;
        if !sandbox.is_owned_by(identity) {
            return Err(ApiError::IdentityMismatch);
        }
        sandbox.parse()
    }

    pub async fn find(&self, identity: &SandboxIdentity) -> Result<Option<Sandbox>, ApiError> {
        let filter = format!("display_name={}", identity.display_name);
        let mut token = String::new();
        let mut tokens = HashSet::new();
        let mut owned = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut request = self
                .management(Method::GET, &["v1", "sandboxes"])?
                .query(&[("filter", filter.as_str()), ("pageSize", "25")]);
            if !token.is_empty() {
                request = request.query(&[("pageToken", token.as_str())]);
            }
            let response = require_success(self.send_management(request).await?)?;
            let page: SandboxPage = json(response, CONTROL_RESPONSE_LIMIT).await?;
            for sandbox in page
                .sandboxes
                .into_iter()
                .filter(|sandbox| sandbox.is_owned_by(identity))
            {
                let candidate = sandbox.parse()?;
                match &owned {
                    Some(previous) if candidate.id != *previous => return Err(ApiError::AmbiguousOwnership),
                    Some(_) => {}
                    None => owned = Some(candidate.id),
                }
            }
            token = page.next_page_token;
            if token.is_empty() {
                return match owned {
                    Some(id) => self.get(&id).await,
                    None => Ok(None),
                };
            }
            if token.len() > MAX_PAGE_TOKEN_LEN || !tokens.insert(token.clone()) {
                return Err(ApiError::InvalidResponse);
            }
        }
        Err(ApiError::InvalidResponse)
    }

    pub async fn get(&self, id: &SandboxId) -> Result<Option<Sandbox>, ApiError> {
        let request = self.management(Method::GET, &["v1", "sandboxes", id.as_str()])?;
        let response = self.send_management(request).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let wire: SandboxWire = json(require_success(response)?, CONTROL_RESPONSE_LIMIT).await?;
        let sandbox = wire.parse()?;
        if sandbox.id != *id {
            return Err(ApiError::IdentityMismatch);
        }
        Ok(Some(sandbox))
    }

    pub async fn delete(&self, id: &SandboxId) -> Result<bool, ApiError> {
        let Some(sandbox) = self.get(id).await? else {
            return Ok(true);
        };
        if sandbox.status == SandboxStatus::Deleting {
            return Ok(false);
        }
        let etag = strong_etag(&sandbox.etag)?;
        let request = self
            .management(Method::DELETE, &["v1", "sandboxes", id.as_str()])?
            .header(IF_MATCH, etag)
            .query(&[("force", "true")]);
        let response = self.send_management(request).await?;
        match response.status() {
            StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(true),
            StatusCode::ACCEPTED | StatusCode::PRECONDITION_FAILED => Ok(false),
            status => Err(ApiError::Http(status)),
        }
    }
}

fn strong_etag(value: &str) -> Result<HeaderValue, ApiError> {
    let inner = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .filter(|value| !value.is_empty())
        .ok_or(ApiError::InvalidResponse)?;
    if inner.bytes().any(|byte| byte <= b' ' || byte == b'"' || byte == 0x7f) {
        return Err(ApiError::InvalidResponse);
    }
    HeaderValue::from_str(value).map_err(|_| ApiError::InvalidResponse)
}
