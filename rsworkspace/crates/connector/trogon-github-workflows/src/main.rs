use std::io::Write;
use std::num::NonZeroU64;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, CommandFactory, FromArgMatches, Parser};
use serde::Serialize;
use serde_json::Value;
use trogon_github_workflows::{GitHub, Review, ReviewDecision, draft_sha256};
use trogon_workflows::cli::Cli;
use trogon_workflows::journal::Journal;

#[derive(Parser)]
struct Options {
    #[command(flatten)]
    config: Config,
    #[command(flatten)]
    cli: Cli,
}

#[derive(Args)]
struct Config {
    #[arg(long)]
    repository: String,
    #[arg(long)]
    repository_id: NonZeroU64,
    #[arg(long)]
    token_file: PathBuf,
    #[arg(long)]
    allow_fork_approval: bool,
}

#[derive(Args)]
struct ReviewArgs {
    #[arg(long)]
    journal: PathBuf,
    #[arg(long)]
    run_id: String,
    /// Omit to inspect the private draft. Publishing requires a prior approval.
    #[arg(long, value_enum, requires_all = ["head_sha", "draft_sha256"])]
    decision: Option<ReviewDecision>,
    #[arg(long, requires = "decision")]
    head_sha: Option<String>,
    #[arg(long, requires = "decision")]
    draft_sha256: Option<String>,
}

#[derive(Serialize)]
struct Inspection<'a> {
    run_id: &'a str,
    repository: &'a Value,
    number: &'a Value,
    head_sha: &'a str,
    draft_sha256: &'a str,
    draft: &'a str,
    decision: Option<trogon_github_workflows::ReviewStatus>,
}

impl ReviewArgs {
    fn run(self, connector: GitHub) -> Result<()> {
        let journal = Journal::open(&self.journal)?;
        let event = journal.completed_event(&self.run_id)?;
        let draft = journal.output(&self.run_id)?.context("run incomplete")?;
        let head = event.payload["pull_request"]["head"]["sha"]
            .as_str()
            .context("missing pull request head")?;
        let digest = draft_sha256(&draft);
        let review = Review {
            run_id: &self.run_id,
            event: &event,
            draft: &draft,
            head_sha: head,
            draft_sha256: &digest,
        };
        let result = match self.decision {
            Some(decision) => {
                let confirmed = Review {
                    head_sha: self.head_sha.as_deref().context("missing head confirmation")?,
                    draft_sha256: self.draft_sha256.as_deref().context("missing draft confirmation")?,
                    ..review
                };
                serde_json::to_value(connector.decide_review(&self.journal, confirmed, decision)?)?
            }
            None => serde_json::to_value(Inspection {
                run_id: &self.run_id,
                repository: &event.payload["repository"]["full_name"],
                number: &event.payload["number"],
                head_sha: head,
                draft_sha256: &digest,
                draft: &draft,
                decision: connector.review_status(&self.journal, review)?,
            })?,
        };
        writeln!(std::io::stdout(), "{result}")?;
        Ok(())
    }
}

fn command() -> clap::Command {
    Options::command().subcommand(ReviewArgs::augment_args(
        clap::Command::new("review").about("Inspect or decide a completed private GitHub review"),
    ))
}

#[tokio::main]
async fn main() -> Result<()> {
    let matches = command().get_matches();
    let config = Config::from_arg_matches(&matches)?;
    let connector = GitHub::new(
        &config.repository,
        config.repository_id,
        config.allow_fork_approval,
        config.token_file,
    )?;
    if let Some(args) = matches.subcommand_matches("review") {
        return ReviewArgs::from_arg_matches(args)?.run(connector);
    }
    Cli::from_arg_matches(&matches)?.run(connector).await
}

#[test]
fn decisions_require_explicit_head_and_draft_but_inspection_does_not() -> Result<()> {
    let args = [
        "trogon-github-workflows",
        "--repository",
        "example/demo",
        "--repository-id",
        "42",
        "--token-file",
        "credentials",
        "review",
        "--journal",
        "state",
        "--run-id",
        "run",
    ];
    let inspect = command().try_get_matches_from(args)?;
    let inspect = ReviewArgs::from_arg_matches(inspect.subcommand_matches("review").context("missing command")?)?;
    assert!(inspect.decision.is_none());
    for decision in ["approve", "reject", "publish"] {
        let mut options = args.to_vec();
        options.extend(["--decision", decision]);
        assert!(command().try_get_matches_from(&options).is_err());
        options.extend(["--head-sha", "revision"]);
        assert!(command().try_get_matches_from(&options).is_err());
        options.extend(["--draft-sha256", "digest"]);
        command().try_get_matches_from(&options)?;
    }
    Ok(())
}

#[test]
fn cli_requires_a_pinned_repository_and_opts_out_of_forks_by_default() -> Result<()> {
    let args = [
        "trogon-github-workflows",
        "--repository",
        "Example/Demo",
        "--repository-id",
        "42",
        "--token-file",
        "credentials",
        "validate",
        "review.workflow.yaml",
    ];
    let options = Options::try_parse_from(args)?;
    assert_eq!(options.config.repository, "Example/Demo");
    assert_eq!(options.config.repository_id.get(), 42);
    assert!(!options.config.allow_fork_approval);
    let mut invalid = args;
    invalid[4] = "0";
    assert!(Options::try_parse_from(invalid).is_err());
    Ok(())
}
