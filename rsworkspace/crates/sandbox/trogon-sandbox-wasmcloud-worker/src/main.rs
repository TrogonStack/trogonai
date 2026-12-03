use clap::Parser;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_observability::{WASMCLOUD_WORKER, bootstrap};
use trogon_sandbox_protocol::register_fence_file;
use trogon_sandbox_wasmcloud_worker::{WorkerArgs, serve};

#[tokio::main]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "A failed startup is reported to the operator on stderr before exit."
    )
)]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = WorkerArgs::parse();
    register_fence_file(args.dispatch_fence_file.as_deref());
    let (_tracing, _registry) = bootstrap("trogon-sandbox-wasmcloud-worker", WASMCLOUD_WORKER, &args.observability)?;
    let cancel = CancellationToken::new();
    let on_signal = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            on_signal.cancel();
        }
    });
    Ok(serve(&args, cancel).await?)
}
