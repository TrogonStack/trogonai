// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
//! `trogonai-demo`: run one Board task end to end and check the answer.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use board_demo::run::{RunSettings, run};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Run one Board task end to end through acp-host and trogonai-agent, sealed")]
struct Args {
    /// NATS with JetStream; `mise run demo:up` starts one here.
    #[arg(long, env = "DEMO_NATS_URL", default_value = "nats://127.0.0.1:34222")]
    nats_url: String,
    /// Where acp-host, board-acp-worker and trogonai-agent are. Defaults to this binary's directory.
    #[arg(long)]
    bin_dir: Option<PathBuf>,
    /// How long the task may take.
    #[arg(long, value_parser = humantime::parse_duration, default_value = "3m")]
    timeout: Duration,
    /// Keep the run directory (agent home, workspace, logs).
    #[arg(long)]
    keep: bool,
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the demo reports its failure to the person running it")
)]
fn main() -> ExitCode {
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(main_inner()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("demo failed: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the demo prints its result for the person running it")
)]
async fn main_inner() -> Result<()> {
    let args = Args::parse();
    let bin_dir = match args.bin_dir {
        Some(dir) => dir,
        None => std::env::current_exe()?
            .parent()
            .context("this binary has no directory")?
            .to_path_buf(),
    };
    let settings = RunSettings {
        nats_url: args.nats_url,
        bin_dir,
        timeout: args.timeout,
    };
    let outcome = Box::pin(run(&settings)).await?;
    println!();
    println!("Task {} ended {}", outcome.task, outcome.state);
    for answer in &outcome.answers {
        println!("Answer: {answer}");
    }
    println!(
        "Model saw {} request(s); read_file offered: {}, called: {}",
        outcome.seen.requests, outcome.seen.read_file_offered, outcome.seen.read_file_called
    );
    let verdict = outcome.verify();
    if verdict.is_ok() && !args.keep {
        let _ = std::fs::remove_dir_all(&outcome.run_dir);
    } else {
        println!("Run directory kept: {}", outcome.run_dir.display());
    }
    verdict?;
    println!(
        "PASS: the agent answered the task with this run's id{}",
        if outcome.seen.read_file_called {
            " and the codename from NOTES.md"
        } else {
            ""
        }
    );
    Ok(())
}
