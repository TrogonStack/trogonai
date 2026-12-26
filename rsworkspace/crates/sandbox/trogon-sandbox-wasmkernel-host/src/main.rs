//! Runs one wasmkernel sandbox for one lease and serves the worker over stdin and stdout.

mod allow_host;
mod allow_host_error;
mod args;
mod constants;
mod doctor;
mod error_code;
mod host_error;
mod in_flight;
mod inherited_env;
mod kernels;
mod kernels_error;
mod logs;
mod output_forwarder;
mod private_dir;
mod private_dir_error;
mod request_error;
mod requests;
mod run;
mod run_script;
mod sandbox;
mod saved_state;
mod saved_state_error;
mod serve;
mod switch;
mod worker_link;

use std::process::ExitCode;

use clap::Parser as _;

use crate::args::Args;

fn main() -> ExitCode {
    let args = Args::parse();
    // The logs would show what replaced this process, so they start after it.
    let cleared = inherited_env::clear(&args);
    logs::start();
    if let Err(e) = cleared {
        return logs::failure(&e.into());
    }
    private_dir::deny_others_new_files();
    if args.doctor {
        return doctor::report(&args);
    }
    match serve::serve(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => logs::failure(&e),
    }
}
