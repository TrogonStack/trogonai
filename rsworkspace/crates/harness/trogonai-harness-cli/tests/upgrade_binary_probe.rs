//! Probes the actual shipped binary through the public upgrade installer.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedEntropy, FixedExecutable, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::{
    Command, ExitStatus, FileSystem, MapEnvironment, ProcessError, ProcessOutput, ProcessSpawn,
};
use trogonai_harness_host_native::{NativeFileSystem, NativeProcessSpawn};
use trogonai_harness_upgrade::{CdnBase, InstallRequest, Installation, Target, UpgradeHost, install};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "trogonai-shipped-version-probe-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("the isolated upgrade test directory is new");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ExtractShippedBinary;

#[async_trait]
impl ProcessSpawn for ExtractShippedBinary {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        if command.program == "tar" {
            std::fs::copy(
                env!("CARGO_BIN_EXE_trogonai-agent"),
                Path::new(&command.args[3]).join("trogonai"),
            )
            .expect("the archive fixture extracts the actual shipped binary");
            Ok(ProcessOutput {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        } else {
            assert_eq!(command.args, ["--version"]);
            NativeProcessSpawn::new().run(command).await
        }
    }
}

#[test]
fn the_public_installer_accepts_the_actual_shipped_version_output_in_both_modes() {
    for installation in [Installation::Replace, Installation::Atomic] {
        let scratch = Scratch::new();
        let files = NativeFileSystem::new();
        let installed = scratch.0.join("installed-trogonai");
        block_on(files.write(&installed, b"the old installed binary")).unwrap();
        let version = block_on(
            NativeProcessSpawn::new().run(Command::new(env!("CARGO_BIN_EXE_trogonai-agent")).arg("--version")),
        )
        .expect("the shipped binary answers --version as a real process");
        assert_eq!(version.status, ExitStatus::Code(0));
        assert_eq!(version.stdout, format!("{}\n", env!("CARGO_PKG_VERSION")).as_bytes());
        let target = Target::stable(env!("CARGO_PKG_VERSION")).unwrap();
        let http = ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(b""))
            .answering(
                ScriptedReply::new(200)
                    .body(b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  trogonai.tar.gz\n"),
            );
        let environment = MapEnvironment::new().with("TMPDIR", scratch.0.to_str().unwrap());
        let executable = FixedExecutable::at(&installed);
        let host = UpgradeHost {
            http: &http,
            files: &files,
            processes: &ExtractShippedBinary,
            entropy: &FixedEntropy::zeroed(),
            environment: &environment,
            executable: &executable,
            timer: &FixedTimer::default(),
        };
        block_on(install(
            &host,
            &InstallRequest {
                target: &target,
                cdn: &CdnBase::from_override("http://127.0.0.1:43123").unwrap(),
                temp_prefix: "extracted",
                progress: None,
                cancel: None,
                installation,
            },
        ))
        .expect("the actual --version output passes the extracted-binary probe");
        assert_eq!(
            block_on(NativeProcessSpawn::new().run(Command::new(installed.to_str().unwrap()).arg("--version")))
                .unwrap()
                .stdout,
            version.stdout
        );
        http.assert_consumed();
        assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 1);
    }
}
