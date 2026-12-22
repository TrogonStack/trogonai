//! Deployment availability is independent of the identity provider and never grants access.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::constants::CAPABILITIES_PATH;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DashboardFeature {
    Board,
    ProviderSettings,
    Gateway,
    WorkerAccess,
    RequestHistory,
    Setup,
    SampleDashboard,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
struct Spec {
    enabled: Vec<DashboardFeature>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub struct DashboardFeatures {
    spec: Spec,
}

#[derive(Debug, thiserror::Error)]
#[error("expected DashboardFeatures with a unique list of known modules and provider-settings for Console modules")]
pub struct DashboardFeaturesError;

impl DashboardFeatures {
    pub fn from_toml(source: &str) -> Result<Self, DashboardFeaturesError> {
        // Serde also accepts positional structs and externally tagged enum objects.
        // Require the same object and string shapes as the Console before enabling anything.
        let document: Value = toml::from_str(source).map_err(|_| DashboardFeaturesError)?;
        if document["kind"] != "DashboardFeatures"
            || document.as_object().is_none_or(|root| root.len() != 2)
            || document["spec"].as_object().is_none_or(|spec| spec.len() != 1)
        {
            return Err(DashboardFeaturesError);
        }
        let names = document["spec"]["enabled"].as_array().ok_or(DashboardFeaturesError)?;
        let mut features = Self::default();
        for name in names {
            if !name.is_string() {
                return Err(DashboardFeaturesError);
            }
            let feature = DashboardFeature::deserialize(name).map_err(|_| DashboardFeaturesError)?;
            if features.enabled(feature) {
                return Err(DashboardFeaturesError);
            }
            features.spec.enabled.push(feature);
        }
        if !features.enabled(DashboardFeature::ProviderSettings)
            && features
                .spec
                .enabled
                .iter()
                .any(|item| *item != DashboardFeature::Board)
        {
            return Err(DashboardFeaturesError);
        }
        Ok(features)
    }

    pub fn enabled(&self, feature: DashboardFeature) -> bool {
        self.spec.enabled.contains(&feature)
    }

    pub fn board_capabilities(&self) -> Self {
        let mut features = Self::default();
        if self.enabled(DashboardFeature::Board) {
            features.spec.enabled.push(DashboardFeature::Board);
        }
        features
    }
}

#[cfg(test)]
mod tests;
