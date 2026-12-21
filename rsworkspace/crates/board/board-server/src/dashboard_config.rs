use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use trogon_dashboard_auth::features::DashboardFeatures;

#[derive(Parser)]
pub(crate) struct Args {
    /// TOML file listing enabled dashboard modules. Without it, serve only the Board APIs.
    #[arg(long, value_name = "PATH")]
    dashboard_config: Option<PathBuf>,
}

impl Args {
    pub(crate) async fn features(&self) -> Result<DashboardFeatures> {
        let Some(path) = &self.dashboard_config else {
            return Ok(DashboardFeatures::default());
        };
        let source = tokio::fs::read_to_string(path)
            .await
            .context("could not read --dashboard-config")?;
        DashboardFeatures::from_toml(&source).context("invalid --dashboard-config")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dashboard_config_requires_an_explicit_readable_toml_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dashboard.toml");
        let args = Args::try_parse_from(["board-server", "--dashboard-config", path.to_str().unwrap()]).unwrap();
        assert!(args.features().await.is_err());
        tokio::fs::create_dir(&path).await.unwrap();
        assert!(args.features().await.is_err());
        tokio::fs::remove_dir(&path).await.unwrap();

        for invalid in [
            "",
            "unclosed = 'private-diagnostic",
            "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board', 'private-diagnostic']",
        ] {
            tokio::fs::write(&path, invalid).await.unwrap();
            let error = args.features().await.unwrap_err();
            assert!(error.to_string().contains("--dashboard-config"));
            assert!(!format!("{error:#}").contains("private-diagnostic"));
        }
        tokio::fs::write(&path, "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board']")
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(args.features().await.unwrap()).unwrap(),
            serde_json::json!({"kind": "DashboardFeatures", "spec": {"enabled": ["board"]}})
        );
        let off = Args::try_parse_from(["board-server"]).unwrap();
        assert_eq!(off.features().await.unwrap(), DashboardFeatures::default());
    }

    #[test]
    fn dashboard_config_rejects_missing_and_repeated_paths() {
        assert!(Args::try_parse_from(["board-server", "--dashboard-config"]).is_err());
        assert!(Args::try_parse_from(["board-server", "--dashboard-config", "a", "--dashboard-config", "b"]).is_err());
    }
}
