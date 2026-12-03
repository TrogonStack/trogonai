use serde::{Deserialize, Serialize};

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
mod tests {
    use super::*;

    #[test]
    fn software_emulation_requires_an_explicit_request() {
        let soft = GuestRuntime {
            os: GuestOs::Darwin,
            architecture: GuestArchitecture::Arm64,
            execution_mode: GuestExecutionMode::Emulated,
            accelerator: None,
        };
        let mut target = GuestTarget {
            os: soft.os,
            architecture: soft.architecture,
            execution_mode: None,
            accelerator: None,
        };
        for mode in [None, Some(GuestExecutionMode::Native), Some(GuestExecutionMode::Wasm)] {
            target.execution_mode = mode;
            assert!(!target.matches(soft));
        }
        target.execution_mode = Some(GuestExecutionMode::Emulated);
        assert!(target.matches(soft));
        for mode in [GuestExecutionMode::Native, GuestExecutionMode::Wasm] {
            assert!(!target.matches(GuestRuntime {
                execution_mode: mode,
                ..soft
            }));
        }
        target.accelerator = Some(GuestAccelerator::Metal);
        assert!(!target.matches(soft));
    }
}
