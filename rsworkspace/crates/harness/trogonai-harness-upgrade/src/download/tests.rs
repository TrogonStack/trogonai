use trogonai_harness_host::memory::{
    FixedEntropy, FixedExecutable, MemoryFileSystem, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::{FilePermissions, ProcessError, ProcessOutput};

use super::*;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Default)]
struct Counted {
    chunks: std::sync::Mutex<Vec<(u64, Option<u64>)>>,
    started: std::sync::Mutex<Vec<Option<u64>>>,
}

impl DownloadProgress for Counted {
    fn start(&self, total: Option<u64>) {
        self.started.lock().expect("counted").push(total);
    }

    fn update(&self, downloaded: u64, total: Option<u64>) {
        self.chunks.lock().expect("counted").push((downloaded, total));
    }
}

struct ScriptedTar {
    status: trogonai_harness_host::ExitStatus,
    seen: std::sync::Mutex<Vec<Command>>,
}

impl ScriptedTar {
    fn exiting(code: i32) -> Self {
        Self {
            status: trogonai_harness_host::ExitStatus::Code(code),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl ProcessSpawn for ScriptedTar {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.seen.lock().expect("tar").push(command);
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: self.status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

#[test]
fn a_download_lands_in_the_file_it_was_aimed_at() {
    let files = MemoryFileSystem::new().with_directory("/tmp/trogonai-upgrade-aa");
    let http =
        ScriptedTransport::new().answering(ScriptedReply::new(200).header("content-length", "7").body(b"archive"));
    let progress = Counted::default();

    futures_executor::block_on(download_file(
        &http,
        &files,
        "http://127.0.0.1:43123/v1/trogonai.tar.gz",
        Path::new("/tmp/trogonai-upgrade-aa/trogonai.tar.gz"),
        Some(&progress),
        None,
    ))
    .expect("a download");

    assert_eq!(
        files.snapshot("/tmp/trogonai-upgrade-aa/trogonai.tar.gz"),
        Some("archive".to_owned())
    );
    assert_eq!(*progress.started.lock().expect("counted"), vec![Some(7)]);
    assert_eq!(*progress.chunks.lock().expect("counted"), vec![(7, Some(7))]);
}

#[test]
fn a_download_the_host_would_not_serve_is_a_download_failure() {
    let files = MemoryFileSystem::new();
    let http = ScriptedTransport::new().answering(ScriptedReply::new(404));

    assert_eq!(
        futures_executor::block_on(download_file(
            &http,
            &files,
            "http://127.0.0.1:43123/v1/trogonai.tar.gz",
            Path::new("/tmp/trogonai.tar.gz"),
            None,
            None,
        )),
        Err(UpgradeError::DownloadFailed)
    );
    assert_eq!(files.snapshot("/tmp/trogonai.tar.gz"), None);
}

#[test]
fn an_archive_matching_what_was_published_verifies() {
    let files = MemoryFileSystem::new().with_bytes("/tmp/trogonai.tar.gz", Vec::new());
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(format!("{EMPTY_SHA256}  trogonai.tar.gz\n").as_bytes()));

    futures_executor::block_on(verify_checksum(
        &http,
        &files,
        Path::new("/tmp/trogonai.tar.gz"),
        "http://127.0.0.1:43123/v1/trogonai.tar.gz.sha256",
        None,
    ))
    .expect("a match");
}

#[test]
fn an_archive_that_is_not_what_was_published_is_a_mismatch_not_a_fetch_failure() {
    let files = MemoryFileSystem::new().with_bytes("/tmp/trogonai.tar.gz", b"tampered".to_vec());
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(format!("{EMPTY_SHA256}  trogonai.tar.gz\n").as_bytes()));

    assert_eq!(
        futures_executor::block_on(verify_checksum(
            &http,
            &files,
            Path::new("/tmp/trogonai.tar.gz"),
            "http://127.0.0.1:43123/v1/trogonai.tar.gz.sha256",
            None,
        )),
        Err(UpgradeError::ChecksumMismatch)
    );
}

#[test]
fn a_checksum_the_host_will_not_serve_is_told_apart_from_one_that_does_not_match() {
    let files = MemoryFileSystem::new().with_bytes("/tmp/trogonai.tar.gz", Vec::new());
    let http = ScriptedTransport::new().answering(ScriptedReply::new(503));

    assert_eq!(
        futures_executor::block_on(verify_checksum(
            &http,
            &files,
            Path::new("/tmp/trogonai.tar.gz"),
            "http://127.0.0.1:43123/v1/trogonai.tar.gz.sha256",
            None,
        )),
        Err(UpgradeError::ChecksumFetchFailed)
    );
}

#[test]
fn a_truncated_digest_never_reaches_the_file_it_would_have_been_compared_against() {
    let files = MemoryFileSystem::new();
    let http = ScriptedTransport::new().answering(ScriptedReply::new(200).body(b"abcd\n"));

    assert_eq!(
        futures_executor::block_on(verify_checksum(
            &http,
            &files,
            Path::new("/tmp/trogonai.tar.gz"),
            "http://127.0.0.1:43123/v1/trogonai.tar.gz.sha256",
            None,
        )),
        Err(UpgradeError::ChecksumMismatch)
    );
}

#[test]
fn extraction_asks_tar_for_the_archive_and_the_destination() {
    let tar = ScriptedTar::exiting(0);

    futures_executor::block_on(extract_tar_gz(
        &tar,
        Path::new("/tmp/trogonai-upgrade-aa/trogonai.tar.gz"),
        Path::new("/tmp/trogonai-upgrade-aa"),
    ))
    .expect("an extraction");

    let seen = tar.seen.lock().expect("tar");
    assert_eq!(seen[0].program, "tar");
    assert_eq!(
        seen[0].args,
        vec![
            "-xzf".to_owned(),
            "/tmp/trogonai-upgrade-aa/trogonai.tar.gz".to_owned(),
            "-C".to_owned(),
            "/tmp/trogonai-upgrade-aa".to_owned(),
        ]
    );
}

#[test]
fn a_tar_that_exits_badly_is_an_extraction_failure() {
    let tar = ScriptedTar::exiting(2);

    assert_eq!(
        futures_executor::block_on(extract_tar_gz(
            &tar,
            Path::new("/tmp/trogonai.tar.gz"),
            Path::new("/tmp"),
        )),
        Err(UpgradeError::ExtractionFailed)
    );
}

#[test]
fn replacing_a_binary_moves_the_replacement_over_the_target() {
    let files = MemoryFileSystem::new()
        .with_file("/tmp/trogonai-old", "old")
        .with_file("/tmp/trogonai-new", "new");

    futures_executor::block_on(replace_binary(
        &files,
        Path::new("/tmp/trogonai-new"),
        Path::new("/tmp/trogonai-old"),
    ))
    .expect("a replacement");

    assert_eq!(files.snapshot("/tmp/trogonai-old"), Some("new".to_owned()));
    assert_eq!(files.snapshot("/tmp/trogonai-new"), None);
}

#[test]
fn a_replacement_that_cannot_be_renamed_is_copied_with_the_bits_that_run_it() {
    let files = MemoryFileSystem::new()
        .with_file("/tmp/trogonai-new", "new")
        .with_permissions("/tmp/trogonai-new", FilePermissions::from_mode(0o755))
        .with_file("/usr/bin/trogonai", "old");

    futures_executor::block_on(copy_binary(
        &files,
        Path::new("/tmp/trogonai-new"),
        Path::new("/usr/bin/trogonai"),
    ))
    .expect("a copy");

    assert_eq!(files.snapshot("/usr/bin/trogonai"), Some("new".to_owned()));
    assert_eq!(
        files.permissions("/usr/bin/trogonai"),
        Some(FilePermissions::from_mode(0o755))
    );
}

#[test]
fn an_atomic_install_never_leaves_the_staging_name_behind() {
    let files = MemoryFileSystem::new()
        .with_file("/tmp/trogonai", "new")
        .with_permissions("/tmp/trogonai", FilePermissions::from_mode(0o755))
        .with_file("/usr/bin/trogonai", "old");
    let entropy = FixedEntropy::repeating(vec![0xab_u8]);

    futures_executor::block_on(install_binary(
        &files,
        &entropy,
        Path::new("/tmp/trogonai"),
        Path::new("/usr/bin/trogonai"),
    ))
    .expect("an install");

    assert_eq!(files.snapshot("/usr/bin/trogonai"), Some("new".to_owned()));
    assert_eq!(
        files.permissions("/usr/bin/trogonai"),
        Some(FilePermissions::from_mode(0o755))
    );
    assert_eq!(files.snapshot("/usr/bin/trogonai.tmp.abababababababab"), None);
}

#[test]
fn a_host_that_will_not_say_where_trogonai_is_running_from_stops_the_upgrade() {
    assert_eq!(
        running_binary(&FixedExecutable::unknown()),
        Err(UpgradeError::SelfExeNotFound)
    );
    assert_eq!(
        running_binary(&FixedExecutable::at("/usr/local/bin/trogonai")),
        Ok(PathBuf::from("/usr/local/bin/trogonai"))
    );
}
