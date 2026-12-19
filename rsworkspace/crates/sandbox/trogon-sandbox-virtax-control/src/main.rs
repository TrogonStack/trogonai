mod input;

use std::ffi::OsString;
use std::io::{Write, stdout};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use tokio_stream::wrappers::ReceiverStream;
use trogon_sandbox_virtax_control::{Control, describe, method, methods, name};
use trogon_std::env::{ReadEnv, SystemEnv};

/// Operate a Virtax cluster directly with an operator identity.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// List control methods without connecting.
    List,
    /// Print input and output definitions for Service.Method, including nested types.
    Describe { method: String },
    /// Read protobuf JSON on stdin. Streams use one JSON object per line.
    Call {
        method: String,
        #[arg(long, env = "VIRTAX_API")]
        api: String,
        /// Omit the bearer credential for sign-in methods.
        #[arg(long)]
        anonymous: bool,
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=86400))]
        timeout_seconds: u64,
    },
    /// Run the installed vx CLI with native arguments and terminal handling.
    Vx {
        #[arg(long, env = "TROGON_SANDBOX_VIRTAX_VX_PATH", default_value = "vx")]
        executable: PathBuf,
        #[arg(last = true, required = true)]
        args: Vec<OsString>,
    },
    /// Run virtax-install with its original cluster TOML, state and arguments.
    Install {
        #[arg(long, env = "VIRTAX_INSTALL_PATH", default_value = "virtax-install")]
        executable: PathBuf,
        #[arg(last = true, required = true)]
        args: Vec<OsString>,
    },
}

#[tokio::main]
async fn main() -> Result<ExitCode> {
    match Cli::parse().action {
        Action::List => {
            for rpc in methods() {
                writeln!(stdout(), "{}", name(&rpc))?;
            }
        }
        Action::Describe { method: selector } => {
            writeln!(
                stdout(),
                "{}",
                serde_json::to_string_pretty(&describe(&method(&selector)?))?
            )?;
        }
        Action::Call {
            method: selector,
            api,
            anonymous,
            timeout_seconds,
        } => {
            let rpc = method(&selector)?;
            let key = if anonymous {
                None
            } else {
                Some(SystemEnv.var("VIRTAX_API_KEY").context("VIRTAX_API_KEY is required")?)
            };
            let deadline = Duration::from_secs(timeout_seconds);
            tokio::time::timeout(deadline, async {
                let (first, rest) = input::read(&rpc).await?;
                let control = Control::connect(&api, key.as_deref()).await?;
                let (send, receive) = tokio::sync::mpsc::channel(2);
                send.try_send(first)
                    .map_err(|_| anyhow::anyhow!("request channel closed"))?;
                let exchange = async {
                    let mut replies = control.call(&rpc, ReceiverStream::new(receive), deadline).await?;
                    let mut received = false;
                    while let Some(reply) = replies
                        .message()
                        .await
                        .map_err(|status| anyhow::anyhow!("Virtax stream failed ({})", status.code()))?
                    {
                        ensure!(rpc.is_server_streaming() || !received, "unexpected extra reply");
                        received = true;
                        let mut output = stdout().lock();
                        serde_json::to_writer(&mut output, &reply)?;
                        writeln!(output)?;
                        output.flush()?;
                    }
                    ensure!(rpc.is_server_streaming() || received, "missing Virtax reply");
                    Ok::<_, anyhow::Error>(())
                };
                tokio::select! {
                    biased;
                    result = input::forward(rest, send) => result,
                    result = exchange => result,
                }
            })
            .await
            .context("Virtax deadline expired")??;
        }
        Action::Vx { executable, args } | Action::Install { executable, args } => {
            let mut command = Command::new(executable);
            command.args(args);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                return Err(command.exec().into());
            }
            #[cfg(not(unix))]
            return Ok(ExitCode::from(
                command
                    .status()?
                    .code()
                    .and_then(|code| u8::try_from(code).ok())
                    .unwrap_or(1),
            ));
        }
    }
    Ok(ExitCode::SUCCESS)
}
