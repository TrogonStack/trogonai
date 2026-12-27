use std::io::Write;
use std::path::PathBuf;

use clap::Parser;
use trogon_provider_gateway::llm;

#[derive(Parser)]
#[command(name = "trogonai-llm-gateway", version, about = "TrogonAI LLM Gateway")]
enum Command {
    /// Show the public receipt verification key and connection pin from operator policy.
    DecisionInfo {
        #[arg(long)]
        settings: PathBuf,
    },
    /// Serve native Responses or Messages for a managed personal account.
    Serve {
        /// Operator policy, grant selection and confirmation key file location.
        #[arg(long)]
        settings: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match Command::parse() {
        Command::DecisionInfo { settings } => {
            let info = llm::decision_info(&settings).await?;
            writeln!(std::io::stdout().lock(), "{info}")?;
        }
        Command::Serve { settings } => llm::serve(&settings).await?,
    }
    Ok(())
}
