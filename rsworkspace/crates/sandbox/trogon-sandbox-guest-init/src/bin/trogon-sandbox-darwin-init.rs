#[cfg(any(target_os = "macos", test))]
#[path = "darwin_init/constants.rs"]
mod constants;

#[path = "darwin_init/telemetry/mod.rs"]
mod telemetry;

#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt as _;

#[cfg(any(target_os = "macos", test))]
#[path = "darwin_init/boot_diagnostic/mod.rs"]
mod boot_diagnostic;

#[cfg(target_os = "macos")]
#[path = "darwin_init/network/mod.rs"]
mod network;
#[cfg(target_os = "macos")]
#[path = "darwin_init/root/mod.rs"]
mod root;

fn main() -> std::process::ExitCode {
    telemetry::initialize();
    #[cfg(target_os = "macos")]
    {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let Some(diagnostic) = boot_diagnostic::BootDiagnostic::from_arguments(&args) else {
            return telemetry::fail(format_args!(
                "requires --managed-wasm-guest --interface en0 inside the managed guest"
            ));
        };
        diagnostic.emit(boot_diagnostic::Phase::HelperEntry, &mut std::io::stderr().lock());
        if let Err(error) = root::prepare() {
            return telemetry::fail(format_args!("managed guest filesystem setup failed: {error}"));
        }
        diagnostic.emit(boot_diagnostic::Phase::FilesystemReady, &mut std::io::stderr().lock());
        if let Err(error) = network::configure() {
            return telemetry::fail(format_args!("managed guest network setup failed: {error}"));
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
        telemetry::fail(format_args!("managed guest actor exec failed: {error}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        telemetry::fail(format_args!("managed Darwin guest startup requires Darwin"))
    }
}
