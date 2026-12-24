use std::path::PathBuf;

use clap::Parser;
use trogon_provider_gateway::llm;

#[derive(Parser)]
#[command(name = "trogonai-llm-gateway", version, about = "TrogonAI LLM Gateway")]
enum Command {
    /// Serve native Responses or Messages for a managed personal account.
    Serve {
        /// Operator policy, grant selection and confirmation key file location.
        #[arg(long)]
        settings: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), llm::ServeError> {
    match Command::parse() {
        Command::Serve { settings } => llm::serve(&settings).await,
    }
}
