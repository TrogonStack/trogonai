//! A release host, a filesystem and a `tar`, for the tests that install things.
//!
//! Every piece is a real implementation of the trait it stands for rather than
//! a stub that returns what the test wants, so an upgrade run against this one
//! takes the same path it takes against a machine: it writes an archive, hashes
//! what it wrote, unpacks it, and replaces a file that was already there.

use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedExecutable, FixedTimer, MemoryFileSystem, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::{
    Command, ExitStatus, FileSystem, MapEnvironment, ProcessError, ProcessOutput, ProcessSpawn,
};
use trogonai_harness_types::Channel;

use crate::install::UpgradeHost;
use crate::target::CurrentBuild;

mod constants;
pub use constants::{ARCHIVE, NEWER_BINARY, OLDER_BINARY, PUBLISHED_VERSION, RUNNING_PATH, USER_DATA};

/// `bytes` as the lowercase hex `sha256sum` would print.
#[must_use]
pub fn digest_of(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    trogonai_harness_types::hex::encode(&digest)
}

/// A release host serving a stable version, then the archive, then its digest.
#[must_use]
pub fn serving_a_release() -> ScriptedTransport {
    ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(format!("{PUBLISHED_VERSION}\n").as_bytes()))
        .answering(ScriptedReply::new(200).body(ARCHIVE))
        .answering(ScriptedReply::new(200).body(format!("{}  trogonai.tar.gz\n", digest_of(ARCHIVE)).as_bytes()))
}

/// A release host serving only the archive and its digest.
///
/// For a test that hands the target over itself rather than fetching one.
#[must_use]
pub fn serving_an_archive() -> ScriptedTransport {
    serving_archives(1)
}

/// A release host serving `count` archives, each followed by its digest.
///
/// For the test that installs one build and then installs another over it.
#[must_use]
pub fn serving_archives(count: usize) -> ScriptedTransport {
    (0..count).fold(ScriptedTransport::new(), |transport, _| {
        transport
            .answering(ScriptedReply::new(200).body(ARCHIVE))
            .answering(ScriptedReply::new(200).body(format!("{}  trogonai.tar.gz\n", digest_of(ARCHIVE)).as_bytes()))
    })
}

/// A `tar` that puts an `trogonai` where unpacking a real archive would.
pub struct UnpackingTar {
    files: MemoryFileSystem,
    seen: Mutex<Vec<Command>>,
    unpacked: Mutex<String>,
}

impl UnpackingTar {
    /// The commands it has been asked to run, oldest first.
    #[must_use]
    pub fn seen(&self) -> Vec<Command> {
        self.seen.lock().expect("tar poisoned").clone()
    }

    /// Changes the binary the next extraction produces.
    ///
    /// For the test that installs one build over another and then installs the
    /// first one back.
    pub fn unpacks(&self, contents: &str) {
        *self.unpacked.lock().expect("tar poisoned") = contents.to_owned();
    }
}

#[async_trait]
impl ProcessSpawn for UnpackingTar {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        if command.program != "tar" {
            assert_eq!(command.args, ["--version"]);
            assert!(self.files.snapshot(&command.program).is_some());
            self.seen.lock().expect("tar poisoned").push(command);
            return Ok(ProcessOutput {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
                stdout: format!("{PUBLISHED_VERSION}\n").into_bytes(),
                stderr: Vec::new(),
            });
        }
        let dest = PathBuf::from(command.args[3].clone());
        self.seen.lock().expect("tar poisoned").push(command);
        let unpacked = self.unpacked.lock().expect("tar poisoned").clone();
        self.files
            .write(&dest.join("trogonai"), unpacked.as_bytes())
            .await
            .expect("an unpacked binary");
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

/// Everything an upgrade reaches the platform through, made of maps.
pub struct Fixture {
    /// Where the archive is written and the running binary is replaced.
    pub files: MemoryFileSystem,
    /// The scripted release host.
    pub http: ScriptedTransport,
    /// The `tar` that unpacks what was downloaded.
    pub tar: UnpackingTar,
    /// What names the temporary directory.
    pub entropy: FixedEntropy,
    /// What `TMPDIR` is read from.
    pub environment: MapEnvironment,
    /// Where the running runtime is.
    pub executable: FixedExecutable,
    /// What the holds and the intervals wait on.
    pub timer: FixedTimer,
}

impl Fixture {
    /// A machine with an older runtime on it and `http` to upgrade from.
    #[must_use]
    pub fn new(http: ScriptedTransport) -> Self {
        let mut files = MemoryFileSystem::new().with_file(RUNNING_PATH, OLDER_BINARY);
        for (path, contents) in USER_DATA {
            files = files.with_file(path, contents);
        }
        Self {
            tar: UnpackingTar {
                files: files.clone(),
                seen: Mutex::new(Vec::new()),
                unpacked: Mutex::new(NEWER_BINARY.to_owned()),
            },
            files,
            http,
            entropy: FixedEntropy::repeating(vec![0x0a_u8]),
            environment: MapEnvironment::new()
                .with("TMPDIR", "/scratch")
                .with(crate::cdn::BASE_URL_ENV, "http://127.0.0.1:43123"),
            executable: FixedExecutable::at(RUNNING_PATH),
            timer: FixedTimer::on(FixedClock::new()),
        }
    }

    /// The host, borrowed from the pieces.
    #[must_use]
    pub fn host(&self) -> UpgradeHost<'_> {
        UpgradeHost {
            http: &self.http,
            files: &self.files,
            processes: &self.tar,
            entropy: &self.entropy,
            environment: &self.environment,
            executable: &self.executable,
            timer: &self.timer,
        }
    }

    /// What is installed on it now.
    #[must_use]
    pub fn installed(&self) -> Option<String> {
        self.files.snapshot(RUNNING_PATH)
    }

    /// The sessions and settings on it now, in the order [`USER_DATA`] names them.
    #[must_use]
    pub fn user_data(&self) -> Vec<Option<String>> {
        USER_DATA.iter().map(|(path, _)| self.files.snapshot(path)).collect()
    }

    /// Whether the sessions and settings are exactly as they were put there.
    #[must_use]
    pub fn user_data_is_untouched(&self) -> bool {
        self.user_data()
            == USER_DATA
                .iter()
                .map(|(_, contents)| Some((*contents).to_owned()))
                .collect::<Vec<_>>()
    }
}

/// A stable build of `version`, running from [`RUNNING_PATH`].
#[must_use]
pub fn running(version: &str) -> CurrentBuild<'_> {
    CurrentBuild::new(Channel::Stable, version, "0123456789ab")
}
