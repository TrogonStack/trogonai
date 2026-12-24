mod guest_architecture_error;

use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub use guest_architecture_error::GuestArchitectureError;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestOs {
    Darwin,
    Linux,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestArchitecture {
    Arm64,
    Amd64,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestExecutionMode {
    Native,
    Wasm,
    Emulated,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuestAccelerator {
    Metal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestTarget {
    pub os: GuestOs,
    pub architecture: GuestArchitecture,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<GuestExecutionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<GuestAccelerator>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestRuntime {
    pub os: GuestOs,
    pub architecture: GuestArchitecture,
    pub execution_mode: GuestExecutionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<GuestAccelerator>,
}

impl GuestArchitecture {
    /// The name an OCI image index and the Kubernetes node label `kubernetes.io/arch` use.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arm64 => "arm64",
            Self::Amd64 => "amd64",
        }
    }
}

/// Accepts the OCI name and the Linux kernel's machine name, because Docker reports the kernel's and Podman the OCI one.
impl FromStr for GuestArchitecture {
    type Err = GuestArchitectureError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "arm64" | "aarch64" => Ok(Self::Arm64),
            "amd64" | "x86_64" => Ok(Self::Amd64),
            _ => Err(GuestArchitectureError(value.to_owned())),
        }
    }
}

impl GuestRuntime {
    /// A Linux guest that runs on its host's own CPU, as a container does.
    pub const fn native_linux(architecture: GuestArchitecture) -> Self {
        Self {
            os: GuestOs::Linux,
            architecture,
            execution_mode: GuestExecutionMode::Native,
            accelerator: None,
        }
    }
}

impl GuestTarget {
    pub fn matches(self, runtime: GuestRuntime) -> bool {
        self.os == runtime.os
            && self.architecture == runtime.architecture
            && self
                .execution_mode
                .map_or(runtime.execution_mode != GuestExecutionMode::Emulated, |mode| {
                    mode == runtime.execution_mode
                })
            && self.accelerator.is_none_or(|accelerator| {
                runtime.accelerator == Some(accelerator)
                    && matches!(
                        (runtime.os, runtime.architecture, runtime.execution_mode),
                        (GuestOs::Darwin, GuestArchitecture::Arm64, GuestExecutionMode::Native)
                    )
            })
    }
}

#[cfg(test)]
mod tests;
