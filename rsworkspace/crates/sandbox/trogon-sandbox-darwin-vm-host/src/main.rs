#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod apple;
mod args;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod disk;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod endpoint;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod ethernet;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod lease;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod snapshot;

use clap::Parser as _;
use std::io::{self, Write};

fn emit(record: serde_json::Value) -> io::Result<()> {
    match writeln!(io::stdout().lock(), "{record}") {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            lease::request_stop();
            Ok(())
        }
        result => result,
    }
}

fn run(args: args::Args) -> std::io::Result<()> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return apple::run(args);
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = args;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "native execution requires Apple Silicon macOS",
        ))
    }
}

fn main() -> std::process::ExitCode {
    if std::env::args_os().skip(1).any(|arg| arg == "--doctor") {
        let _ = args::Doctor::parse();
        return if emit(probe()).is_ok() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::FAILURE
        };
    }
    match run(args::Args::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Darwin VM host: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn probe() -> serde_json::Value {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let available = apple::available();
        serde_json::json!({"backend":"apple_virtualization","guest_arch":"arm64","available":available,"cold_disk_snapshot":available,
            "live_mount":available,"metal":available && apple::metal_available(),"memory_restore":false})
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    serde_json::json!({"backend":"unsupported","guest_arch":"arm64","available":false,"cold_disk_snapshot":false,
        "live_mount":false,"metal":false,"memory_restore":false})
}
