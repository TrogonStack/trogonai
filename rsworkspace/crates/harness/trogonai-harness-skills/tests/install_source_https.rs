//! Public source parsing and installation policy regressions.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_skills::{
    FetchFailedError, InstallError, InstallHost, InstallSource, InstallSourceError, ManagedSkills, SkillFetcher,
};

#[test]
fn plain_http_sources_are_refused_in_every_supported_input_form() {
    for source in [
        "http://example.test/owner/repo.git",
        " \thttp://example.test/owner/repo@v1\r\n",
        "HTTP://example.test/owner/repo.git",
        "http://localhost/owner/repo.git",
        "http://skills.sh/owner/repo/review",
        "npx skills add http://example.test/owner/repo.git --skill review",
        "bunx skills add --skill=review http://skills.sh/owner/repo/review",
    ] {
        assert_eq!(
            InstallSource::parse(source, None),
            Err(InstallSourceError::InsecureUrl),
            "{source:?} must not be an accepted install source"
        );
    }
}

#[test]
fn secure_sources_and_local_paths_keep_their_existing_meaning() {
    for (source, expected_source, expected_filter) in [
        (
            "https://example.test/owner/repo.git",
            "https://example.test/owner/repo.git",
            None,
        ),
        ("git@github.com:owner/repo.git", "git@github.com:owner/repo.git", None),
        ("owner/repo@review", "owner/repo", Some("review")),
        ("https://skills.sh/owner/repo/review", "owner/repo", Some("review")),
        ("skills.sh/owner/repo/review", "owner/repo", Some("review")),
        (
            "npx skills add https://example.test/owner/repo.git --skill review",
            "https://example.test/owner/repo.git",
            Some("review"),
        ),
        (
            "bunx skills add git@github.com:owner/repo.git --skill=review",
            "git@github.com:owner/repo.git",
            Some("review"),
        ),
        ("/src/path@v1", "/src/path@v1", None),
        ("./path@v1", "./path@v1", None),
        ("../path@v1", "../path@v1", None),
        ("~/path@v1", "~/path@v1", None),
        ("./http://example.test/repo", "./http://example.test/repo", None),
    ] {
        let parsed = InstallSource::parse(source, None).expect("supported source");
        assert_eq!(parsed.source, expected_source, "{source}");
        assert_eq!(parsed.filter, expected_filter, "{source}");
    }
}

#[derive(Default)]
struct RecordingFetcher(Mutex<Vec<String>>);

#[async_trait]
impl SkillFetcher for RecordingFetcher {
    async fn clone_into(&self, url: &str, _destination: &Path) -> Result<(), FetchFailedError> {
        self.0.lock().expect("fetch log").push(url.to_owned());
        Ok(())
    }
}

#[test]
fn a_plain_http_install_is_refused_before_fetching_or_creating_storage() {
    for source in [
        "http://example.test/owner/repo.git",
        "http://skills.sh/owner/repo/review",
        "npx skills add http://example.test/owner/repo.git",
        "bunx skills add http://skills.sh/owner/repo/review",
    ] {
        let files = MemoryFileSystem::new();
        let locks = PrivateStore::new(MemoryPrivateDir::new());
        let entropy = FixedEntropy::repeating([1, 2]);
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let cancel = CancelToken::new();
        let fetcher = RecordingFetcher::default();
        let installer = ManagedSkills::new(InstallHost {
            files: &files,
            locks: &locks,
            entropy: &entropy,
            clock: &clock,
            timer: &timer,
            cancel: &cancel,
            fetcher: &fetcher,
            scratch_root: Path::new("/scratch"),
        });

        let installed = block_on(installer.install_from_source(Path::new("/skills"), source, None));

        assert!(
            matches!(installed, Err(InstallError::Source(InstallSourceError::InsecureUrl))),
            "{source:?} must be refused"
        );
        assert!(fetcher.0.lock().expect("fetch log").is_empty());
        assert!(block_on(files.metadata(Path::new("/skills"))).is_err());
        assert!(block_on(files.metadata(Path::new("/scratch"))).is_err());
    }
}
