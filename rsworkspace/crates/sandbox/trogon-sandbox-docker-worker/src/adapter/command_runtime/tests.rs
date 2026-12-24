use std::sync::atomic::AtomicBool;

use bollard::{API_DEFAULT_VERSION, Docker};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::OnceCell;
use trogon_sandbox_contract::GuestArchitecture;

use super::{CommandRuntime, RuntimeMount, elf_architecture, labels};
use crate::adapter::constants::{DIGEST_LABEL, NONCE_LABEL, OWNER_LABEL};
use crate::stalled_daemon::constants::GIVE_UP;
use crate::stalled_daemon::stalled_docker;

mod seed_writer_tests;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MACHINE_X86_64: u16 = 62;
const MACHINE_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;

fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
    bytes[offset..offset + value.len()].copy_from_slice(value);
}

/// A minimal little-endian 64-bit Linux ELF header followed by one program header.
fn elf(machine: u16, segment: u32) -> Vec<u8> {
    let mut bytes = vec![0; 120];
    put(&mut bytes, 0, b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    put(&mut bytes, 16, &2_u16.to_le_bytes());
    put(&mut bytes, 18, &machine.to_le_bytes());
    put(&mut bytes, 20, &1_u32.to_le_bytes());
    put(&mut bytes, 32, &64_u64.to_le_bytes());
    put(&mut bytes, 54, &56_u16.to_le_bytes());
    put(&mut bytes, 56, &1_u16.to_le_bytes());
    put(&mut bytes, 64, &segment.to_le_bytes());
    bytes
}

#[test]
fn static_executables_report_their_architecture() -> TestResult {
    assert_eq!(
        elf_architecture(&elf(MACHINE_X86_64, PT_LOAD))?,
        GuestArchitecture::Amd64
    );
    assert_eq!(
        elf_architecture(&elf(MACHINE_AARCH64, PT_LOAD))?,
        GuestArchitecture::Arm64
    );
    Ok(())
}

#[test]
fn dynamic_or_malformed_executables_are_refused() {
    assert!(elf_architecture(&elf(MACHINE_X86_64, PT_INTERP)).is_err());
    assert!(elf_architecture(&elf(1, PT_LOAD)).is_err());
    assert!(elf_architecture(b"not an executable").is_err());
    assert!(elf_architecture(&[]).is_err());

    let mut big_endian = elf(MACHINE_X86_64, PT_LOAD);
    big_endian[5] = 2;
    assert!(elf_architecture(&big_endian).is_err());

    let mut abi = elf(MACHINE_X86_64, PT_LOAD);
    put(&mut abi, 20, &2_u32.to_le_bytes());
    assert!(elf_architecture(&abi).is_err());

    let mut no_headers = elf(MACHINE_X86_64, PT_LOAD);
    put(&mut no_headers, 56, &0_u16.to_le_bytes());
    assert!(elf_architecture(&no_headers).is_err());

    let mut past_end = elf(MACHINE_X86_64, PT_LOAD);
    put(&mut past_end, 32, &4096_u64.to_le_bytes());
    assert!(elf_architecture(&past_end).is_err());

    let mut truncated = elf(MACHINE_X86_64, PT_LOAD);
    truncated.truncate(63);
    assert!(elf_architecture(&truncated).is_err());
}

#[test]
fn ownership_labels_carry_the_owner_digest_and_registration() {
    let labels = labels("owner", "digest", "nonce");
    assert_eq!(labels.len(), 3);
    assert_eq!(labels.get(OWNER_LABEL).map(String::as_str), Some("owner"));
    assert_eq!(labels.get(DIGEST_LABEL).map(String::as_str), Some("digest"));
    assert_eq!(labels.get(NONCE_LABEL).map(String::as_str), Some("nonce"));
}

#[test]
fn loading_hashes_the_artifact_and_names_its_volume_after_the_digest() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("supervisor");
    std::fs::write(&path, elf(MACHINE_X86_64, PT_LOAD))?;
    let runtime = CommandRuntime::load(&path, "owner".into())?;
    assert_eq!(runtime.digest().len(), 64);
    assert!(runtime.digest().bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(runtime.volume_name().contains(runtime.digest()));
    assert_eq!(runtime.architecture, GuestArchitecture::Amd64);
    let other = CommandRuntime::load(&path, "owner".into())?;
    assert_eq!(other.digest(), runtime.digest());
    assert_ne!(other.volume_name(), runtime.volume_name());
    Ok(())
}

#[test]
fn loading_refuses_bad_owners_missing_files_and_non_executables() -> TestResult {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("supervisor");
    std::fs::write(&path, elf(MACHINE_X86_64, PT_LOAD))?;
    assert!(CommandRuntime::load(&path, String::new()).is_err());
    assert!(CommandRuntime::load(&path, "bad\nowner".into()).is_err());
    assert!(CommandRuntime::load(&path, "o".repeat(1025)).is_err());
    assert!(CommandRuntime::load(&directory.path().join("absent"), "owner".into()).is_err());
    assert!(CommandRuntime::load(directory.path(), "owner".into()).is_err());
    let text = directory.path().join("text");
    std::fs::write(&text, b"plain text")?;
    assert!(CommandRuntime::load(&text, "owner".into()).is_err());
    Ok(())
}

#[test]
fn a_runtime_mount_binds_its_volume_read_only_and_names_the_executable() {
    let mount = RuntimeMount {
        volume: "volume".into(),
        root: "/runtime".into(),
        digest: "digest".into(),
    };
    assert_eq!(mount.binding(), "volume:/runtime:ro,nocopy");
    assert_eq!(mount.executable(), "/runtime/supervisor");
}

/// Answers each request in turn with the next status and message.
async fn answer(listener: TcpListener, replies: Vec<(&str, &str)>) -> std::io::Result<()> {
    for (status, message) in replies {
        let body = format!(r#"{{"message":"{message}"}}"#);
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (mut stream, _) = listener.accept().await?;
        let mut request = Vec::new();
        let mut chunk = [0; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(chunk.get(..read).unwrap_or_default());
        }
        stream.write_all(reply.as_bytes()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_seed_writer_podman_loses_mid_lookup_counts_as_removed() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let docker = Docker::connect_with_http(&endpoint, 5, API_DEFAULT_VERSION)?;
    let api = tokio::spawn(answer(
        listener,
        vec![
            (
                "500 Internal Server Error",
                "no container with ID 4f0c found in database: no such container",
            ),
            ("404 Not Found", "no such container"),
        ],
    ));
    let runtime = CommandRuntime {
        artifact: Vec::new().into(),
        digest: "digest".into(),
        architecture: GuestArchitecture::Amd64,
        owner: "owner".into(),
        nonce: "nonce".into(),
        volume_name: "volume".into(),
        seed_name: "seed".into(),
        failed: AtomicBool::new(false),
        volume: OnceCell::new(),
        reports_family: OnceCell::new(),
    };

    runtime.remove_seed_writer(&docker).await?;

    api.await??;
    Ok(())
}

#[tokio::test]
async fn a_verification_download_that_stalls_mid_body_fails_naming_the_call() -> TestResult {
    let docker = stalled_docker("head").await?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("supervisor");
    std::fs::write(&path, elf(MACHINE_X86_64, PT_LOAD))?;
    let runtime = CommandRuntime::load(&path, "owner".into())?;

    let verified = tokio::time::timeout(
        GIVE_UP,
        runtime.verify_bytes(&docker, "container", "/runtime/supervisor"),
    )
    .await?;

    assert!(verified.is_err_and(|error| error.to_string().starts_with("download_from_container sent no data")));
    Ok(())
}

/// Only a probe that affirmed family reporting enables a destroyed custody to settle. An artifact that never
/// said so — one built before family reporting — must leave such a retirement unproven and pending, and a
/// later absent flag must never take back an affirmative one.
#[test]
fn family_reporting_is_proven_only_by_an_affirmative_probe() {
    let unaffirming = CommandRuntime {
        artifact: Vec::new().into(),
        digest: "digest".into(),
        architecture: GuestArchitecture::Amd64,
        owner: "owner".into(),
        nonce: "nonce".into(),
        volume_name: "volume".into(),
        seed_name: "seed".into(),
        failed: AtomicBool::new(false),
        volume: OnceCell::new(),
        reports_family: OnceCell::new(),
    };
    assert!(!unaffirming.reports_family());
    unaffirming.note_family_reporting(None);
    unaffirming.note_family_reporting(Some(false));
    assert!(!unaffirming.reports_family());
    unaffirming.note_family_reporting(Some(true));
    assert!(unaffirming.reports_family());
    unaffirming.note_family_reporting(None);
    unaffirming.note_family_reporting(Some(false));
    assert!(unaffirming.reports_family());
}
