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
mod tests;
