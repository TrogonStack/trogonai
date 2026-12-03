#[cfg(any(target_os = "macos", test))]
#[path = "darwin_init/boot_diagnostic.rs"]
mod boot_diagnostic;

#[cfg(target_os = "macos")]
#[path = "darwin_init/network.rs"]
mod network;
#[cfg(target_os = "macos")]
#[path = "darwin_init/root.rs"]
mod root;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt as _;
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let Some(diagnostic) = boot_diagnostic::BootDiagnostic::from_arguments(&args) else {
            eprintln!("requires --managed-wasm-guest --interface en0 inside the managed guest");
            return std::process::ExitCode::FAILURE;
        };
        diagnostic.emit(boot_diagnostic::Phase::HelperEntry, &mut std::io::stderr().lock());
        if let Err(error) = root::prepare() {
            eprintln!("managed guest filesystem setup failed: {error}");
            return std::process::ExitCode::FAILURE;
        }
        diagnostic.emit(boot_diagnostic::Phase::FilesystemReady, &mut std::io::stderr().lock());
        if let Err(error) = network::configure() {
            eprintln!("managed guest network setup failed: {error}");
            return std::process::ExitCode::FAILURE;
        }
        let mut actor = std::process::Command::new("/usr/libexec/trogon-sandbox-actor-agent");
        actor.args([
            "--reverse-control",
            "192.0.2.1:8110",
            "--bootstrap-address",
            "192.0.2.1:8111",
        ]);
        diagnostic.configure_actor(&mut actor);
        diagnostic.emit(boot_diagnostic::Phase::NetworkReady, &mut std::io::stderr().lock());
        let error = actor.exec();
        eprintln!("managed guest actor exec failed: {error}");
        std::process::ExitCode::FAILURE
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("managed Darwin guest startup requires Darwin");
        std::process::ExitCode::FAILURE
    }
}
