use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::fs::Metadata;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::entry::FileIdentity;

use super::*;
use crate::contract::SkillSource;
use crate::skill::{Skill, SkillName};

/// A fetcher that writes a skill wherever it is pointed, and says where.
#[derive(Default)]
struct Cloning {
    asked: Mutex<Vec<(String, PathBuf)>>,
    refuse: bool,
}

#[async_trait]
impl SkillFetcher for Cloning {
    async fn clone_into(&self, url: &str, destination: &Path) -> Result<(), FetchFailedError> {
        self.asked
            .lock()
            .expect("asked poisoned")
            .push((url.to_owned(), destination.to_path_buf()));
        if self.refuse {
            return Err(FetchFailedError("nothing answered".to_owned()));
        }
        Ok(())
    }
}

/// A filesystem that refuses the rename committing a staged copy.
struct Brittle {
    inner: MemoryFileSystem,
}

#[async_trait]
impl FileSystem for Brittle {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(path).await
    }
    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.inner.write(path, contents).await
    }
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(path).await
    }
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove(path).await
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove_dir(path).await
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.inner.create_dir_all(path).await
    }
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        if leaf_of(from) == "staged" {
            return Err(FsError::PermissionDenied(to.to_path_buf()));
        }
        self.inner.rename(from, to).await
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.inner.canonicalize(path).await
    }
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(path).await
    }
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.inner.entry_identity(path).await
    }
}

/// Everything one install needs, held so the borrows outlive the call.
struct Bench {
    locks: PrivateStore,
    entropy: FixedEntropy,
    clock: FixedClock,
    timer: FixedTimer,
    cancel: CancelToken,
    fetcher: Cloning,
}

impl Bench {
    fn new() -> Self {
        Self::with_fetcher(Cloning::default())
    }

    fn with_fetcher(fetcher: Cloning) -> Self {
        let clock = FixedClock::new();
        Self {
            locks: PrivateStore::new(MemoryPrivateDir::new()),
            entropy: FixedEntropy::repeating([7, 9]),
            timer: FixedTimer::on(clock.clone()),
            clock,
            cancel: CancelToken::new(),
            fetcher,
        }
    }

    fn host<'bench>(&'bench self, files: &'bench dyn FileSystem) -> InstallHost<'bench> {
        InstallHost {
            files,
            locks: &self.locks,
            entropy: &self.entropy,
            clock: &self.clock,
            timer: &self.timer,
            cancel: &self.cancel,
            fetcher: &self.fetcher,
            scratch_root: Path::new("/scratch"),
        }
    }
}

fn skill(name: &str) -> String {
    format!("---\nname: {name}\ndescription: what {name} is for\n---\n\nbody\n")
}

fn names(result: &InstallResult) -> Vec<&str> {
    result.installed.iter().map(String::as_str).collect()
}

#[test]
fn a_directory_that_is_one_skill_installs_under_the_name_it_declares() {
    let files = MemoryFileSystem::new()
        .with_file("/src/review/SKILL.md", skill("review"))
        .with_file("/src/review/notes.md", "detail");
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    let installed =
        block_on(managed.install_from_source(Path::new("/home/skills"), "/src/review", None)).expect("install");

    assert_eq!(names(&installed), ["review"]);
    assert_eq!(
        block_on(files.read(Path::new("/home/skills/review/notes.md"))).expect("copied"),
        b"detail"
    );
}

#[test]
fn every_skill_under_a_source_comes_across_and_a_filter_takes_only_one() {
    let files = MemoryFileSystem::new()
        .with_file("/src/pack/review/SKILL.md", skill("review"))
        .with_file("/src/pack/plan/SKILL.md", skill("plan"));
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    let all = block_on(managed.install_from_source(Path::new("/one"), "/src/pack", None)).expect("all");
    assert_eq!(names(&all), ["plan", "review"]);

    let one = block_on(managed.install_from_source(Path::new("/two"), "/src/pack", Some("review"))).expect("one");
    assert_eq!(names(&one), ["review"]);
    assert!(block_on(files.metadata(Path::new("/two/plan"))).is_err());
}

#[test]
fn a_directory_the_managed_root_would_not_accept_is_stepped_over() {
    let files = MemoryFileSystem::new()
        .with_file("/src/pack/.hidden/SKILL.md", skill("hidden"))
        .with_file("/src/pack/review/SKILL.md", skill("review"));
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    let installed = block_on(managed.install_from_source(Path::new("/skills"), "/src/pack", None)).expect("install");

    assert_eq!(names(&installed), ["review"]);
    assert!(block_on(files.metadata(Path::new("/skills/.hidden"))).is_err());
}

#[test]
fn the_repositorys_own_history_is_not_part_of_the_skill() {
    let files = MemoryFileSystem::new()
        .with_file("/src/review/SKILL.md", skill("review"))
        .with_file("/src/review/.git/config", "remote")
        .with_file("/src/review/.gitignore", "target");
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    block_on(managed.install_from_source(Path::new("/skills"), "/src/review", None)).expect("install");

    assert!(block_on(files.metadata(Path::new("/skills/review/.git/config"))).is_err());
    assert!(block_on(files.metadata(Path::new("/skills/review/.gitignore"))).is_err());
}

#[test]
fn installing_over_a_skill_replaces_it_and_keeps_no_transaction() {
    let files = MemoryFileSystem::new()
        .with_file("/src/review/SKILL.md", skill("review"))
        .with_file("/src/review/notes.md", "new")
        .with_file("/skills/review/SKILL.md", skill("review"))
        .with_file("/skills/review/notes.md", "old")
        .with_file("/skills/review/stale.md", "gone");
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    block_on(managed.install_from_source(Path::new("/skills"), "/src/review", None)).expect("install");

    assert_eq!(
        block_on(files.read(Path::new("/skills/review/notes.md"))).expect("replaced"),
        b"new"
    );
    assert!(block_on(files.metadata(Path::new("/skills/review/stale.md"))).is_err());
    let left = block_on(files.read_dir(Path::new("/skills"))).expect("listing");
    assert_eq!(left, [PathBuf::from("/skills/review")]);
}

#[test]
fn a_commit_that_cannot_happen_puts_back_what_was_already_there() {
    let inner = MemoryFileSystem::new()
        .with_file("/src/review/SKILL.md", skill("review"))
        .with_file("/skills/review/SKILL.md", skill("review"))
        .with_file("/skills/review/notes.md", "old");
    let files = Brittle { inner: inner.clone() };
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    let refused = block_on(managed.install_from_source(Path::new("/skills"), "/src/review", None))
        .expect_err("the commit cannot happen");

    assert!(matches!(refused, InstallError::File(FsError::PermissionDenied(_))));
    assert_eq!(
        block_on(inner.read(Path::new("/skills/review/notes.md"))).expect("restored"),
        b"old"
    );
}

#[test]
fn a_source_that_is_not_on_this_machine_is_fetched_before_it_is_read() {
    let files = MemoryFileSystem::new();
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));
    block_on(managed.install_from_source(Path::new("/skills"), "owner/pack", None)).expect("install");
    let asked = bench.fetcher.asked.lock().expect("asked poisoned").clone();

    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, "https://github.com/owner/pack.git");
    assert!(asked[0].1.starts_with("/scratch"));
    assert!(block_on(files.metadata(&asked[0].1)).is_err());
}

#[test]
fn a_source_that_cannot_be_fetched_installs_nothing() {
    let files = MemoryFileSystem::new();
    let bench = Bench::with_fetcher(Cloning {
        asked: Mutex::default(),
        refuse: true,
    });
    let managed = ManagedSkills::new(bench.host(&files));

    let refused =
        block_on(managed.install_from_source(Path::new("/skills"), "owner/pack", None)).expect_err("nothing answered");

    assert!(matches!(refused, InstallError::Fetch(_)));
}

#[test]
fn a_template_names_itself_after_the_directory_it_is_written_into() {
    let files = MemoryFileSystem::new();
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    let written = block_on(managed.create_skill_template(Path::new("/skills"), "review")).expect("write");

    assert_eq!(written, PathBuf::from("/skills/review/SKILL.md"));
    let content = block_on(files.read_to_string(&written)).expect("read");
    assert!(content.starts_with("---\nname: review\n"));
}

#[test]
fn a_name_that_reaches_out_of_the_managed_root_is_refused_every_way_in() {
    let files = MemoryFileSystem::new().with_file("/etc/passwd", "root");
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    assert!(matches!(
        block_on(managed.remove_skill(Path::new("/skills"), "../etc")),
        Err(InstallError::InvalidName(_))
    ));
    assert!(matches!(
        block_on(managed.create_skill_template(Path::new("/skills"), "../etc")),
        Err(InstallError::InvalidName(_))
    ));
    assert!(block_on(files.read(Path::new("/etc/passwd"))).is_ok());
}

#[test]
fn removing_a_skill_takes_everything_under_it_and_nothing_beside_it() {
    let files = MemoryFileSystem::new()
        .with_file("/skills/review/SKILL.md", skill("review"))
        .with_file("/skills/review/deep/notes.md", "detail")
        .with_file("/skills/plan/SKILL.md", skill("plan"));
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));

    block_on(managed.remove_skill(Path::new("/skills"), "review")).expect("remove");

    assert!(block_on(files.metadata(Path::new("/skills/review"))).is_err());
    assert!(block_on(files.metadata(Path::new("/skills/plan/SKILL.md"))).is_ok());
    block_on(managed.remove_skill(Path::new("/skills"), "review")).expect("already gone");
}

#[test]
fn an_install_waits_for_the_one_already_holding_the_skill_and_then_gives_up() {
    let files = MemoryFileSystem::new().with_file("/src/review/SKILL.md", skill("review"));
    let bench = Bench::new();
    let held = block_on(async {
        let directory = LeafName::new(LOCK_DIR_NAME).expect("lock directory");
        let locks = bench.locks.child(&directory).await.expect("locks");
        locks
            .lock(
                &LeafName::new("review").expect("name"),
                LOCK_DEADLINE,
                &bench.clock,
                &bench.timer,
                &bench.cancel,
            )
            .await
            .expect("held")
    });

    let managed = ManagedSkills::new(bench.host(&files));
    let refused = block_on(managed.install_from_source(Path::new("/skills"), "/src/review", None))
        .expect_err("somebody else has it");

    assert!(matches!(refused, InstallError::LockBusy(name) if name == "review"));
    assert!(block_on(files.metadata(Path::new("/skills/review"))).is_err());
    drop(held);
}
fn listed(name: &str, path: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("the fixture names are ordinary"),
        String::new(),
        PathBuf::from(path),
        source,
    )
}

fn notice(result: &CommandResult) -> &Notice {
    match result {
        CommandResult::Notice(notice) => notice,
        other => panic!("expected a notice, got {other:?}"),
    }
}

#[test]
fn a_line_nothing_recognises_is_answered_with_what_the_command_takes() {
    let files = MemoryFileSystem::new();
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));
    let request = CommandRequest::new(Path::new("/home/skills"), &[]);

    block_on(async {
        let usage = managed.execute(managed.parse("wat"), request).await.expect("answered");
        assert_eq!(notice(&usage).text, USAGE_NOTICE);
        assert!(!notice(&usage).reload);

        let where_from = managed.execute(managed.parse("path"), request).await.expect("answered");
        assert_eq!(
            notice(&where_from).text,
            format!("{WORKSPACE_ROOTS_NOTICE}\ntrogonai-agent managed install root: /home/skills\n{ROOTS_NOTICE}")
        );

        assert_eq!(
            managed.execute(managed.parse(""), request).await.expect("answered"),
            CommandResult::OpenMenu
        );
    });
}

#[test]
fn showing_a_skill_focuses_the_menu_and_showing_a_stranger_says_so() {
    let files = MemoryFileSystem::new();
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));
    let skills = [listed("review", "/home/skills/review", SkillSource::GlobalTrogonai)];
    let request = CommandRequest::new(Path::new("/home/skills"), &skills);

    block_on(async {
        assert_eq!(
            managed
                .execute(managed.parse("show review"), request)
                .await
                .expect("answered"),
            CommandResult::FocusMenu("review".to_owned())
        );
        let absent = managed
            .execute(managed.parse("show plan"), request)
            .await
            .expect("answered");
        assert_eq!(notice(&absent).text, "Skill 'plan' not found.");
    });
}

#[test]
fn a_source_holding_nothing_wanted_is_told_apart_from_one_that_failed() {
    let files = MemoryFileSystem::new().with_file("/src/pack/readme.md", "no skills here");
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));
    let request = CommandRequest::new(Path::new("/home/skills"), &[]);

    block_on(async {
        let empty = managed
            .execute(managed.parse("add /src/pack"), request)
            .await
            .expect("answered");
        assert_eq!(notice(&empty).text, "No skills found (no SKILL.md files).");

        let filtered = managed
            .execute(managed.parse("add /src/pack --skill review"), request)
            .await
            .expect("answered");
        assert_eq!(notice(&filtered).text, "Skill 'review' not found in the repository.");
    });

    let unreachable = Bench::with_fetcher(Cloning {
        asked: Mutex::default(),
        refuse: true,
    });
    let managed = ManagedSkills::new(unreachable.host(&files));
    let refused = block_on(managed.execute(managed.parse("add owner/pack"), request)).expect("answered");
    assert_eq!(
        notice(&refused).text,
        "Failed to install. Check the source path or URL and try again."
    );
}

#[test]
fn creating_a_skill_reports_where_it_went_and_refuses_a_name_that_is_a_path() {
    let files = MemoryFileSystem::new();
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));
    let request = CommandRequest::new(Path::new("/home/skills"), &[]);

    block_on(async {
        let written = managed
            .execute(managed.parse("create review"), request)
            .await
            .expect("answered");
        assert_eq!(notice(&written).text, "Created /home/skills/review/SKILL.md");
        assert!(notice(&written).reload);

        let refused = managed
            .execute(managed.parse("create ../etc"), request)
            .await
            .expect("answered");
        assert_eq!(
            notice(&refused).text,
            "Invalid skill name. Use a single directory name without '/' or '\\'."
        );
        assert!(!notice(&refused).reload);
    });
}

#[test]
fn only_a_skill_this_side_installed_can_be_removed_here() {
    let files = MemoryFileSystem::new()
        .with_file("/home/skills/review/SKILL.md", skill("review"))
        .with_file("/work/.claude/skills/plan/SKILL.md", skill("plan"));
    let bench = Bench::new();
    let managed = ManagedSkills::new(bench.host(&files));
    let skills = [
        listed("review", "/home/skills/review", SkillSource::GlobalTrogonai),
        listed("plan", "/work/.claude/skills/plan", SkillSource::WorkspaceClaude),
    ];
    let request = CommandRequest::new(Path::new("/home/skills"), &skills);

    block_on(async {
        let elsewhere = managed
            .execute(managed.parse("remove plan"), request)
            .await
            .expect("answered");
        assert_eq!(
            notice(&elsewhere).text,
            format!(
                "Skill 'plan' comes from {}, not the trogonai managed install root. Remove it from /work/.claude/skills/plan.",
                SkillSource::WorkspaceClaude.label()
            )
        );
        assert!(files.metadata(Path::new("/work/.claude/skills/plan")).await.is_ok());

        let removed = managed
            .execute(managed.parse("remove review"), request)
            .await
            .expect("answered");
        assert_eq!(notice(&removed).text, "Removed skill 'review'.");
        assert!(notice(&removed).reload);
        assert!(files.metadata(Path::new("/home/skills/review")).await.is_err());

        let absent = managed
            .execute(managed.parse("remove ghost"), request)
            .await
            .expect("answered");
        assert_eq!(notice(&absent).text, "Skill 'ghost' not found.");
    });
}
