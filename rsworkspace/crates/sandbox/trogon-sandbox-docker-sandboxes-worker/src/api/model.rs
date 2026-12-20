use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogon_sandbox_contract::{BootMode, GuestArchitecture};

use super::ApiError;
use super::constants::OWNER_LABEL;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxId(String);

impl SandboxId {
    pub fn new(value: &str) -> Result<Self, ApiError> {
        if value.is_empty()
            || value.len() > 256
            || matches!(value, "." | "..")
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(ApiError::InvalidId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub struct SandboxIdentity {
    pub(super) fingerprint: String,
    pub(super) display_name: String,
}

impl SandboxIdentity {
    pub fn new(tenant: &str, lease: &str, attempt: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"trogon-docker-sandboxes-v1");
        for field in [tenant, lease, attempt] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        let fingerprint = hex::encode(hash.finalize());
        let display_name = format!("trogon-{}", &fingerprint[..57]);
        Self {
            fingerprint,
            display_name,
        }
    }
}

pub struct CreateRequest {
    pub image_ref: String,
    pub boot_mode: BootMode,
    pub environment: BTreeMap<String, String>,
    pub ttl_seconds: Option<u32>,
    pub cpus: u32,
    pub memory_mib: u32,
    /// `None` lets Docker choose.
    pub guest_architecture: Option<GuestArchitecture>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SandboxWire {
    pub(super) name: String,
    pub(super) uid: String,
    #[serde(default)]
    pub(super) display_name: String,
    pub(super) core: SandboxCore,
}

impl SandboxWire {
    pub(super) fn parse(self) -> Result<Sandbox, ApiError> {
        if self.name.strip_prefix("sandboxes/") != Some(self.uid.as_str()) {
            return Err(ApiError::IdentityMismatch);
        }
        Ok(Sandbox {
            id: SandboxId::new(&self.uid)?,
            status: self.core.status,
            etag: self.core.etag,
            endpoint: self.core.endpoint,
        })
    }

    pub(super) fn is_owned_by(&self, identity: &SandboxIdentity) -> bool {
        self.display_name == identity.display_name && self.core.labels.get(OWNER_LABEL) == Some(&identity.fingerprint)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SandboxCore {
    status: SandboxStatus,
    etag: String,
    endpoint: Option<Endpoint>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

pub struct Sandbox {
    pub id: SandboxId,
    pub status: SandboxStatus,
    pub(super) etag: String,
    pub(super) endpoint: Option<Endpoint>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum SandboxStatus {
    Creating,
    Starting,
    Running,
    Stopping,
    Stopped,
    Failed,
    Deleting,
    Degraded,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Endpoint {
    pub(super) uri: String,
    pub(super) protocol: String,
    pub(super) credential_audience: String,
    pub(super) sandbox: String,
    pub(super) sandbox_uid: String,
    pub(super) api_version: String,
    pub(super) capabilities: Vec<String>,
    pub(super) authentication: EndpointAuthentication,
}

#[derive(Deserialize)]
pub(super) struct EndpointAuthentication {
    pub(super) scheme: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecRequest {
    pub cmd: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub incomplete: bool,
}
