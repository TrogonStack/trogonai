use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_host::memory::{FixedEntropy, MemoryFileSystem};
use trogonai_harness_host::process::ProcessError;
use trogonai_harness_host::{MapEnvironment, Tracer};

use super::*;

#[test]
fn docker_mcp_launch_preparation_injects_one_private_cidfile() {
    let entropy = FixedEntropy::repeating([0xab]);
    let environment = MapEnvironment::new().with("TMPDIR", "/tmp");
    let mut prepared = prepare(
        &[
            "/usr/local/bin/docker".to_owned(),
            "run".to_owned(),
            "--rm".to_owned(),
            "-i".to_owned(),
            "fixture".to_owned(),
        ],
        &entropy,
        &environment,
    );

    assert_eq!(prepared.argv.len(), 7);
    assert_eq!(prepared.argv[2], "--cidfile");
    let cleanup = prepared.take_cleanup().expect("cleanup registered");
    assert_eq!(prepared.argv[3], cleanup.cidfile_path);
    assert!(prepared.argv[3].starts_with("/tmp/trogonai-mcp-"));
    assert!(prepared.argv[3].ends_with(".cid"));

    let mut explicit = prepare(
        &[
            "docker".to_owned(),
            "run".to_owned(),
            "--cidfile=/tmp/owned.cid".to_owned(),
            "fixture".to_owned(),
        ],
        &entropy,
        &environment,
    );
    assert_eq!(explicit.argv.len(), 4);
    assert!(explicit.take_cleanup().is_none());

    let mut unrelated = prepare(
        &["podman".to_owned(), "run".to_owned(), "fixture".to_owned()],
        &entropy,
        &environment,
    );
    assert_eq!(unrelated.argv.len(), 3);
    assert!(unrelated.take_cleanup().is_none());
}

#[test]
fn docker_mcp_cleanup_accepts_only_bounded_hexadecimal_container_ids() {
    let files = MemoryFileSystem::new().with_directory("/scratch");
    let root = "/scratch";
    let cidfile = format!("{root}/fixture.cid");

    futures_executor::block_on(async {
        files
            .write(Path::new(&cidfile), b"0123456789abcdef\n")
            .await
            .expect("write cidfile");
        let valid = read_container_id(&files, Path::new(&cidfile)).await.expect("valid id");
        assert_eq!(valid, "0123456789abcdef");

        files
            .write(Path::new(&cidfile), b"not-a-container-id\n")
            .await
            .expect("rewrite cidfile");
        assert_eq!(
            read_container_id(&files, Path::new(&cidfile)).await,
            Err(ReadContainerIdError::Invalid)
        );
    });
}

struct RecordingProcess {
    seen: Mutex<Vec<Command>>,
    output: ProcessOutput,
}

#[async_trait]
impl ProcessSpawn for RecordingProcess {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.seen.lock().expect("process poisoned").push(command);
        Ok(self.output.clone())
    }
}

#[test]
fn docker_mcp_cleanup_runs_rm_and_logs_success() {
    let files = MemoryFileSystem::new().with_directory("/tmp");
    let cidfile = "/tmp/trogonai-mcp-deadbeef.cid";
    futures_executor::block_on(async {
        files
            .write(Path::new(cidfile), b"0123456789abcdef\n")
            .await
            .expect("write cidfile");
    });

    let process = Arc::new(RecordingProcess {
        seen: Mutex::new(Vec::new()),
        output: ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        },
    });
    let tracer = Tracer::disabled();
    let cleanup = Cleanup {
        docker_command: "docker".to_owned(),
        cidfile_path: cidfile.to_owned(),
        environ: None,
    };

    futures_executor::block_on(cleanup.run(&files, process.as_ref(), &tracer));

    let seen = process.seen.lock().expect("process poisoned");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].program, "docker");
    assert_eq!(seen[0].args, ["rm", "-f", "0123456789abcdef"]);
    assert!(
        futures_executor::block_on(files.metadata(Path::new(cidfile))).is_err(),
        "cidfile removed after cleanup"
    );
}
