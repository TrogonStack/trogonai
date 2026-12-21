//! Deployment availability is independent of the identity provider and never grants access.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CAPABILITIES_PATH: &str = "/api/capabilities";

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
mod tests {
    use super::*;

    #[test]
    fn only_explicit_features_are_available_and_each_server_publishes_its_own() {
        let empty = DashboardFeatures::default();
        assert_eq!(
            serde_json::to_string(&empty).unwrap(),
            r#"{"kind":"DashboardFeatures","spec":{"enabled":[]}}"#
        );
        assert!(!empty.enabled(DashboardFeature::Board));
        let off = DashboardFeatures::from_toml("kind = 'DashboardFeatures'\n[spec]\nenabled = []").unwrap();
        assert_eq!(off, empty);
        let console = DashboardFeatures::from_toml(
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['provider-settings', 'setup']",
        )
        .unwrap();
        assert_eq!(console.board_capabilities(), empty);
        let all = DashboardFeatures::from_toml(
            r#"kind = "DashboardFeatures"
            [spec]
            enabled = ["board", "provider-settings", "gateway", "worker-access", "request-history", "setup", "sample-dashboard"]"#,
        ).unwrap();
        assert_eq!(
            serde_json::to_string(&all.board_capabilities()).unwrap(),
            r#"{"kind":"DashboardFeatures","spec":{"enabled":["board"]}}"#
        );
    }

    #[test]
    fn invalid_input_never_enables_a_subset() {
        for input in [
            "",
            r#"{"kind":"DashboardFeatures","spec":{"enabled":["board"]}}"#,
            "kind = 'DashboardFeatures'",
            "[spec]\nenabled = ['board']",
            "kind = 'Other'\n[spec]\nenabled = ['board']",
            "kind = 'DashboardFeatures'\nspec = [['board']]",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = [{board = {}}]",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = 'board'",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', true]",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'unknown']",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'board']",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'gateway']",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board']\nenabled = []",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board']\nextra = true",
            "kind = 'DashboardFeatures'\nextra = true\n[spec]\nenabled = []",
        ] {
            assert!(DashboardFeatures::from_toml(input).is_err(), "{input}");
        }
    }
}
