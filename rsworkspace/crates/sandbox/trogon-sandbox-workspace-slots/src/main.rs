#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    cli::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("Workspace slots require a Unix host");
    std::process::ExitCode::FAILURE
}

#[cfg(unix)]
mod cli;
