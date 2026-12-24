#![allow(clippy::expect_used, clippy::panic)]
//! Git reads the runtime makes on its own, against a repository whose config names
//! programs.
//!
//! A cloned repository can point `core.fsmonitor`, `core.hooksPath`,
//! `core.pager`, `diff.external`, a diff driver and a filter driver at programs
//! of its choosing. Every one of them here appends its name to a marker file, so
//! a read that ran any of them leaves the marker behind.

#![cfg(all(unix, not(target_arch = "wasm32")))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::env::HomeDirectory;
use trogonai_harness_host::{Command, ParentEnvironment, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_host_native::{NativeFileSystem, NativeProcessSpawn, SystemClock};
use trogonai_harness_permissions::command_effect::{Admission, EnvironmentProfile, TargetOs, plan};
use trogonai_harness_tooling::direct_execution::{DirectRun, Unwatched, execute_direct_read_only};
use trogonai_harness_tooling::environment_for_profile;
use trogonai_harness_workspace::{
    DiscoveryOptions, FileDiscovery, GitUserConfig, GrepQuery, GrepSearch, RelativePath, Source, TRUSTED_GIT_PROGRAMS,
    TrackedFiles, WorkspaceRoot,
};

const PLANTED: &[(&str, &str)] = &[
    ("fsmonitor", "exit 1\n"),
    ("post-index-change", "exit 0\n"),
    ("pager", "exec /bin/cat\n"),
    ("external", "exit 0\n"),
    ("diffcmd", "exit 0\n"),
    ("textconv", "exec /bin/cat \"$1\"\n"),
    ("clean", "exec /bin/cat\n"),
    ("smudge", "exec /bin/cat\n"),
    ("process", "exit 1\n"),
];

struct Poisoned {
    root: PathBuf,
    work: PathBuf,
    home: PathBuf,
    marker: PathBuf,
}

impl Poisoned {
    fn new() -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-poisoned-repository-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let work = root.join("work");
        let home = root.join("home");
        let planted = root.join("planted");
        for dir in [&work, &home, &planted] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        let fixture = Self {
            marker: root.join("ran"),
            root,
            work,
            home,
        };

        fs::write(
            fixture.work.join(".gitattributes"),
            "*.txt filter=cleaner diff=evil\n*.proc filter=processor\n",
        )
        .expect("attributes");
        fs::write(fixture.work.join(".gitignore"), "ignored/\n").expect("ignore file");
        fs::write(fixture.work.join("tracked.txt"), "aaaa needle\n").expect("tracked file");
        fs::write(fixture.work.join("data.proc"), "pppp needle\n").expect("processed file");
        fixture.setup_git(&git, &["init", "-q", "-b", "main"]);
        fixture.setup_git(&git, &["add", "."]);
        fixture.setup_git(&git, &["commit", "-q", "-m", "initial"]);

        fs::write(fixture.work.join("tracked.txt"), "bbbb needle\n").expect("dirty tracked file");
        fs::write(fixture.work.join("data.proc"), "qqqq needle\n").expect("dirty processed file");
        fs::write(fixture.work.join("untracked.txt"), "untracked needle\n").expect("untracked");
        fs::create_dir_all(fixture.work.join("ignored")).expect("ignored directory");
        fs::write(fixture.work.join("ignored/x.txt"), "ignored needle\n").expect("ignored file");

        for (name, body) in PLANTED {
            let path = planted.join(name);
            fs::write(
                &path,
                format!("#!/bin/sh\necho {name} >> '{}'\n{body}", fixture.marker.display()),
            )
            .expect("planted program");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("planted program is executable");
        }
        let program = |name: &str| planted.join(name).display().to_string();
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(fixture.work.join(".git/config"))
            .expect("repository config");
        std::io::Write::write_all(
            &mut config,
            format!(
                "[core]\n\tfsmonitor = \"{}\"\n\thooksPath = \"{}\"\n\tpager = \"{}\"\n\
                 [diff]\n\texternal = \"{}\"\n\
                 [diff \"evil\"]\n\tcommand = \"{}\"\n\ttextconv = \"{}\"\n\
                 [filter \"cleaner\"]\n\tclean = \"{}\"\n\tsmudge = \"{}\"\n\trequired = true\n\
                 [filter \"processor\"]\n\tprocess = \"{}\"\n",
                program("fsmonitor"),
                planted.display(),
                program("pager"),
                program("external"),
                program("diffcmd"),
                program("textconv"),
                program("clean"),
                program("smudge"),
                program("process"),
            )
            .as_bytes(),
        )
        .expect("poisoned config");
        Some(fixture)
    }

    fn setup_git(&self, git: &Path, arguments: &[&str]) {
        let status = std::process::Command::new(git)
            .args([
                "-c",
                "user.name=trogonai",
                "-c",
                "user.email=trogonai@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(arguments)
            .current_dir(&self.work)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("fixture git runs");
        assert!(status.success(), "fixture git {arguments:?} failed");
    }

    fn workspace(&self) -> WorkspaceRoot {
        let real = fs::canonicalize(&self.work).expect("fixture path resolves");
        WorkspaceRoot::new(real).expect("an absolute fixture root")
    }

    fn process(&self) -> Arc<InFixture> {
        Arc::new(InFixture {
            inner: NativeProcessSpawn::new(),
            work: self.work.clone(),
            home: self.home.clone(),
        })
    }

    fn home(&self) -> HomeDirectory {
        HomeDirectory::new(self.home.display().to_string()).expect("an absolute fixture home")
    }

    fn discovery(&self) -> FileDiscovery {
        FileDiscovery::new(Arc::new(NativeFileSystem::new())).with_git_user_config(GitUserConfig::at_home(self.home()))
    }

    fn assert_nothing_ran(&self, read: &str) {
        let ran = fs::read_to_string(&self.marker).unwrap_or_default();
        assert!(
            ran.is_empty(),
            "{read} ran programs the repository config named: {ran:?}"
        );
    }
}

impl Drop for Poisoned {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The native host, kept to the fixture: a command that names no directory
/// runs in the fixture, and git reads no configuration from the machine the
/// test runs on, so only the repository's own config is in play.
struct InFixture {
    inner: NativeProcessSpawn,
    work: PathBuf,
    home: PathBuf,
}

#[async_trait]
impl ProcessSpawn for InFixture {
    async fn run(&self, mut command: Command) -> Result<ProcessOutput, ProcessError> {
        if command.cwd.is_none() {
            command.cwd = Some(self.work.clone());
        }
        if command.parent_environment == ParentEnvironment::Kept {
            command.env.insert("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned());
            command
                .env
                .insert("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned());
            command.env.insert("HOME".to_owned(), self.home.display().to_string());
        }
        self.inner.run(command).await
    }
}

fn named(found: &trogonai_harness_workspace::Discovered) -> Vec<&str> {
    found.paths.iter().map(RelativePath::as_str).collect()
}

fn target() -> TargetOs {
    if cfg!(target_os = "macos") {
        TargetOs::MacOs
    } else {
        TargetOs::Linux
    }
}

#[test]
fn listing_a_poisoned_repository_runs_none_of_its_programs() {
    let Some(fixture) = Poisoned::new() else {
        return;
    };
    let discovery = fixture.discovery();
    let root = fixture.workspace();
    let cancel = CancelToken::new();

    for (tracked, expected) in [
        (
            TrackedFiles::Tracked,
            &[".gitattributes", ".gitignore", "data.proc", "tracked.txt"][..],
        ),
        (
            TrackedFiles::TrackedAndUntracked,
            &[
                ".gitattributes",
                ".gitignore",
                "data.proc",
                "tracked.txt",
                "untracked.txt",
            ][..],
        ),
        (TrackedFiles::UntrackedOnly, &["untracked.txt"][..]),
    ] {
        let found = block_on(discovery.files(&root, &DiscoveryOptions::new().with_tracked(tracked), &cancel))
            .expect("the listing succeeded");
        assert_eq!(found.source, Source::Repository, "{tracked:?}");
        assert_eq!(named(&found), expected, "{tracked:?}");
    }
    let directories = block_on(discovery.directories(&root, &DiscoveryOptions::new(), &cancel))
        .expect("the directory listing succeeded");
    assert!(named(&directories).is_empty(), "{directories:?}");

    fixture.assert_nothing_ran("listing files");
}

#[test]
fn searching_a_poisoned_repository_runs_none_of_its_programs() {
    let Some(fixture) = Poisoned::new() else {
        return;
    };
    let search = GrepSearch::new(fixture.discovery());
    let root = fixture.workspace();
    let cancel = CancelToken::new();
    let query = GrepQuery::new("needle");

    let found = block_on(search.directory_matches(&root, root.as_path(), &query, &DiscoveryOptions::new(), &cancel))
        .expect("the search succeeded");
    assert!(!found.matches.is_empty(), "the tracked needle is found");
    block_on(search.directory_counts(&root, root.as_path(), &query, &DiscoveryOptions::new(), &cancel))
        .expect("the count succeeded");

    fixture.assert_nothing_ran("searching");
}

#[test]
fn a_draft_snapshot_of_a_poisoned_repository_runs_none_of_its_programs() {
    let Some(fixture) = Poisoned::new() else {
        return;
    };

    let snapshot = block_on(trogonai_harness_tools::github::git_snapshot(&*fixture.process()));

    assert!(snapshot.in_repository(), "{}", snapshot.text());
    assert!(snapshot.text().contains("tracked.txt"), "{}", snapshot.text());
    fixture.assert_nothing_ran("the draft snapshot");
}

#[test]
fn direct_git_inspection_of_a_poisoned_repository_runs_none_of_its_programs() {
    let Some(fixture) = Poisoned::new() else {
        return;
    };
    let cwd = fixture.workspace();

    for command in [
        "git status",
        "git status --short --branch",
        "git diff",
        "git diff --stat",
        "git log --oneline -n 5",
    ] {
        let Admission::DirectReadOnly(planned) = plan(command, &cwd.as_path().display().to_string(), false, target())
        else {
            panic!("{command} is direct read-only inspection");
        };
        let result = block_on(execute_direct_read_only(
            &DirectRun::of(&planned),
            &NativeProcessSpawn::new(),
            &SystemClock::new(),
            &mut Unwatched,
        ))
        .unwrap_or_else(|error| panic!("{command} produced no result: {error}"));
        if command == "git diff --stat" {
            assert!(result.output.contains("tracked.txt"), "{}", result.output);
        }
        fixture.assert_nothing_ran(command);
    }
}

/// A git for a fixture, kept away from any repository the test was started in.
///
/// A caller that set `GIT_DIR`, `GIT_INDEX_FILE` and the like would otherwise
/// have the fixture's `add` and `commit` land in its own repository, and one
/// that set `GIT_CONFIG` would have the fixture's `git config` write to that
/// file instead of the fixture's own.
fn fixture_git(git: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(git);
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ] {
        command.env_remove(variable);
    }
    command
}

/// A partial clone whose blobs were left on a remote that names its own fetch program.
///
/// Reading a diff stat needs the missing blobs, and git fetches them on demand
/// unless told not to, which runs `remote.origin.uploadpack` from the clone's
/// own config.
struct PartialClone {
    root: PathBuf,
    clone: PathBuf,
    marker: PathBuf,
}

impl PartialClone {
    fn new() -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-partial-clone-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let origin = root.join("origin");
        let clone = root.join("clone");
        let home = root.join("home");
        for dir in [&origin, &home] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        let fixture = Self {
            marker: root.join("ran"),
            clone,
            root,
        };
        let run = |cwd: &Path, arguments: &[&str]| {
            let status = fixture_git(&git)
                .args([
                    "-c",
                    "user.name=trogonai",
                    "-c",
                    "user.email=trogonai@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(arguments)
                .current_dir(cwd)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("HOME", &home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("fixture git runs");
            assert!(status.success(), "fixture git {arguments:?} failed");
        };

        run(&origin, &["init", "-q", "-b", "main"]);
        fs::write(origin.join("a.txt"), "first\n").expect("first file");
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-q", "-m", "first"]);
        fs::write(origin.join("a.txt"), "second\n").expect("changed file");
        run(&origin, &["commit", "-q", "-am", "second"]);
        run(&origin, &["config", "uploadpack.allowFilter", "true"]);
        let url = format!("file://{}", origin.display());
        let clone = fixture.clone.display().to_string();
        run(
            &fixture.root,
            &["clone", "-q", "--filter=blob:none", "--no-checkout", &url, &clone],
        );

        let fetcher = fixture.root.join("fetcher");
        fs::write(
            &fetcher,
            format!("#!/bin/sh\necho uploadpack >> '{}'\nexit 1\n", fixture.marker.display()),
        )
        .expect("planted fetch program");
        fs::set_permissions(&fetcher, fs::Permissions::from_mode(0o755)).expect("fetch program is executable");
        run(
            &fixture.clone,
            &["config", "remote.origin.uploadpack", &fetcher.display().to_string()],
        );
        // A repository can allow its own transport by name, which outranks a
        // `protocol.allow` passed on the command line.
        run(&fixture.clone, &["config", "protocol.file.allow", "always"]);
        Some(fixture)
    }
}

impl Drop for PartialClone {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn direct_git_inspection_of_a_partial_clone_fetches_nothing() {
    let Some(fixture) = PartialClone::new() else {
        return;
    };
    let cwd = fs::canonicalize(&fixture.clone).expect("fixture path resolves");

    for command in ["git log --stat", "git log --shortstat", "git diff --cached --stat"] {
        let Admission::DirectReadOnly(planned) = plan(command, &cwd.display().to_string(), false, target()) else {
            panic!("{command} is direct read-only inspection");
        };
        let _ = block_on(execute_direct_read_only(
            &DirectRun::of(&planned),
            &NativeProcessSpawn::new(),
            &SystemClock::new(),
            &mut Unwatched,
        ));
        let ran = fs::read_to_string(&fixture.marker).unwrap_or_default();
        assert!(ran.is_empty(), "{command} ran the clone's fetch program: {ran:?}");
    }
}

/// A repository whose log format asks for signature status and whose config
/// names the programs that would check it.
///
/// `%G?` in `format.pretty` verifies the signature on every signed commit it
/// prints, whatever `log.showSignature` says, and verification runs the
/// program the config names for that signature's format.
struct SignedHistory {
    root: PathBuf,
    work: PathBuf,
    marker: PathBuf,
    git: PathBuf,
}

impl SignedHistory {
    fn new() -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-signed-history-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let work = root.join("work");
        let home = root.join("home");
        for dir in [&work, &home] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        let fixture = Self {
            marker: root.join("ran"),
            git: git.clone(),
            work,
            root,
        };
        let git_output = |arguments: &[&str], input: Option<&[u8]>| {
            let mut child = fixture_git(&git)
                .args([
                    "-c",
                    "user.name=trogonai",
                    "-c",
                    "user.email=trogonai@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(arguments)
                .current_dir(&fixture.work)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("HOME", &home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("fixture git runs");
            if let Some(input) = input {
                std::io::Write::write_all(child.stdin.as_mut().expect("fixture stdin"), input).expect("fixture input");
            }
            drop(child.stdin.take());
            let output = child.wait_with_output().expect("fixture git finishes");
            assert!(output.status.success(), "fixture git {arguments:?} failed");
            String::from_utf8(output.stdout).expect("fixture output is text")
        };

        git_output(&["init", "-q", "-b", "main"], None);
        fs::write(fixture.work.join("a.txt"), "a\n").expect("tracked file");
        git_output(&["add", "."], None);
        git_output(&["commit", "-q", "-m", "first"], None);
        let unsigned = git_output(&["cat-file", "commit", "HEAD"], None);
        let (header, message) = unsigned.split_once("\n\n").expect("a commit has a message");
        for (name, signature) in [
            (
                "openpgp",
                "-----BEGIN PGP SIGNATURE-----\n \n iQ==\n -----END PGP SIGNATURE-----",
            ),
            (
                "ssh",
                "-----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----",
            ),
        ] {
            let signed = format!("{header}\ngpgsig {signature}\n\n{name} {message}");
            let id = git_output(
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                Some(signed.as_bytes()),
            );
            git_output(&["update-ref", &format!("refs/heads/{name}"), id.trim()], None);
        }

        let verifier = fixture.root.join("verifier");
        fs::write(
            &verifier,
            format!("#!/bin/sh\necho verifier >> '{}'\nexit 1\n", fixture.marker.display()),
        )
        .expect("planted verifier");
        fs::set_permissions(&verifier, fs::Permissions::from_mode(0o755)).expect("verifier is executable");
        let allowed = fixture.root.join("allowed_signers");
        fs::write(&allowed, "trogonai@example.invalid ssh-ed25519 AAAA\n").expect("allowed signers");
        let verifier = verifier.display().to_string();
        for (key, value) in [
            ("format.pretty", "format:%h %G? %s"),
            ("gpg.program", verifier.as_str()),
            ("gpg.openpgp.program", verifier.as_str()),
            ("gpg.ssh.program", verifier.as_str()),
            ("gpg.x509.program", verifier.as_str()),
            ("gpg.ssh.allowedSignersFile", &allowed.display().to_string()),
        ] {
            git_output(&["config", key, value], None);
        }
        Some(fixture)
    }
}

impl Drop for SignedHistory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn direct_git_log_of_signed_history_runs_no_verifier_the_repository_names() {
    let Some(fixture) = SignedHistory::new() else {
        return;
    };
    let cwd = fs::canonicalize(&fixture.work).expect("fixture path resolves");

    for branch in ["openpgp", "ssh"] {
        let checkout = fixture_git(&fixture.git)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])
            .current_dir(&cwd)
            .status()
            .expect("fixture git runs");
        assert!(checkout.success(), "fixture HEAD moves to {branch}");
        for command in ["git log", "git log --stat", "git log -n 1"] {
            let Admission::DirectReadOnly(planned) = plan(command, &cwd.display().to_string(), false, target()) else {
                panic!("{command} is direct read-only inspection");
            };
            let _ = block_on(execute_direct_read_only(
                &DirectRun::of(&planned),
                &NativeProcessSpawn::new(),
                &SystemClock::new(),
                &mut Unwatched,
            ));
            let ran = fs::read_to_string(&fixture.marker).unwrap_or_default();
            assert!(
                ran.is_empty(),
                "{command} on {branch} ran the repository's verifier: {ran:?}"
            );
        }
    }
}

#[test]
fn direct_git_inspection_of_a_partial_clone_fetches_nothing_where_git_ignores_the_lazy_fetch_switch() {
    let Some(fixture) = PartialClone::new() else {
        return;
    };
    let cwd = fs::canonicalize(&fixture.clone).expect("fixture path resolves");
    // A git that predates `GIT_NO_LAZY_FETCH` behaves as if it were not set,
    // so the planned argv is run here with the profile minus that one entry.
    let environment: Vec<(&str, &str)> = environment_for_profile(EnvironmentProfile::GitReadOnly)
        .iter()
        .copied()
        .filter(|(name, _)| *name != "GIT_NO_LAZY_FETCH")
        .collect();

    for command in ["git log --stat", "git log --shortstat", "git diff --cached --stat"] {
        let Admission::DirectReadOnly(planned) = plan(command, &cwd.display().to_string(), false, target()) else {
            panic!("{command} is direct read-only inspection");
        };
        let stage = &planned.stages[0];
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
            .expect("the fixture found a trusted git");
        let _ = std::process::Command::new(git)
            .args(&stage.argv[1..])
            .env_clear()
            .envs(environment.iter().copied())
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let ran = fs::read_to_string(&fixture.marker).unwrap_or_default();
        assert!(ran.is_empty(), "{command} ran the clone's fetch program: {ran:?}");
    }
}
