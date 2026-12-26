mod args;
mod host_args;

use anyhow::Context as _;
use clap::{CommandFactory as _, FromArgMatches as _, Parser as _};
use trogon_sandbox_observability::{CheckReport, WASMKERNEL_WORKER, bootstrap, worker_doctor_options};
use trogon_sandbox_protocol::{AuthorityConfig, AuthorityMode, nats_connect};
use trogon_sandbox_wasmkernel_worker::serve;
use trogon_std::env::SystemEnv;

use crate::args::Args;
use crate::host_args::HostArgs;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let diagnostics =
        Args::command().after_help("Has the host start a sandbox as a lease would and run a command in it.");
    if let Some(options) = worker_doctor_options(diagnostics) {
        return doctor(&options).await;
    }
    let args = Args::parse();
    let _guards = bootstrap(
        "trogon-sandbox-wasmkernel-worker",
        WASMKERNEL_WORKER,
        &args.observability,
    )?;
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .context("connecting to NATS")?;
    let health = args.observability.health().clone();
    health.require_nats(&client);
    let shutdown = shutdown_signal()?;
    serve(
        client,
        args.config(),
        AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?),
        health.clone(),
        async move {
            shutdown.await;
            health.begin_shutdown();
        },
    )
    .await
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "The doctor CLI reports actionable preflight failures to its caller on stderr."
    )
)]
async fn doctor(options: &clap::ArgMatches) -> anyhow::Result<()> {
    let mut report = CheckReport::default();
    let name = "wasmkernel host and kernels";
    match HostArgs::from_arg_matches(options) {
        Ok(host) => {
            let checked = host.program().check().await;
            if let Err(error) = &checked {
                eprintln!("{error}");
            }
            report.require(
                name,
                checked.is_ok(),
                "Check the host binary, the kernel set and its digest, the cache folder and the limits.",
            );
        }
        Err(_) => report.require(name, false, "Supply --host-binary, --kernels and --kernels-sha256."),
    }
    Ok(report.finish(options.get_flag("json"))?)
}

fn shutdown_signal() -> anyhow::Result<impl Future<Output = ()>> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}
