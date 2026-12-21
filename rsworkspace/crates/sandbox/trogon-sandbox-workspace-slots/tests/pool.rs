#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs::{self, File},
    num::NonZeroU16,
    os::unix::fs::{DirBuilderExt, MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use fs2::FileExt;
use trogon_sandbox_workspace_slots::{
    PoolConfig, RepositoryId, ReservationId, SHARED_OBJECTS_MOUNT_PATH, SlotError, SlotPool, SlotStatus,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    _temp: tempfile::TempDir,
    source: PathBuf,
    config: PoolConfig,
    repository: RepositoryId,
}

impl Fixture {
    fn new(count: u16) -> Result<Self, Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let source = base.join("upstream");
        fs::create_dir(&source)?;
        git(&source, &["init", "--initial-branch=main"])?;
        fs::write(source.join("file.txt"), "before")?;
        symlink("file.txt", source.join("tracked-link"))?;
        git(&source, &["add", "."])?;
        git(&source, &["commit", "-m", "Initial"])?;
        let repository: RepositoryId = "project".parse()?;
        let remote = source.to_str().ok_or("upstream path not UTF-8")?.parse()?;
        let config = PoolConfig {
            root: base.join("pool"),
            slot_count: NonZeroU16::new(count).ok_or("slot count must be positive")?,
            repositories: BTreeMap::from([(repository.clone(), remote)]),
            prepare_git_index: false,
        };
        Ok(Self {
            _temp: temp,
            source,
            config,
            repository,
        })
    }
}

fn git(path: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .arg("-C")
        .arg(path)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

#[test]
fn shared_clone_pins_each_commit_in_one_bare_store_across_release_and_replay() -> TestResult {
    let fixture = Fixture::new(2)?;
    let pool = SlotPool::initialize(fixture.config.clone())?;
    let first_commit = git(&fixture.source, &["rev-parse", "HEAD"])?.parse()?;
    let first_id = ReservationId::generate();
    let first = pool.acquire_clone_with_shared_objects(first_id, &fixture.repository, &first_commit)?;
    let store = first
        .shared_objects
        .as_ref()
        .ok_or("shared checkout omitted its object directory")?;
    let mirror = store.parent().ok_or("object directory has no bare mirror")?;
    assert_eq!(git(mirror, &["rev-parse", "--is-bare-repository"])?, "true");
    assert_eq!(git(mirror, &["config", "gc.pruneExpire"])?, "never");
    assert_eq!(
        fs::read_to_string(first.path.join(".git/objects/info/alternates"))?,
        format!("{SHARED_OBJECTS_MOUNT_PATH}\n")
    );
    assert_eq!(fs::read_to_string(first.path.join("file.txt"))?, "before");
    assert_eq!(fs::read_link(first.path.join("tracked-link"))?, Path::new("file.txt"));
    assert_eq!(
        fs::read_dir(first.path.join(".git/objects"))?.count(),
        2,
        "a shared checkout should own only empty pack and info directories"
    );

    fs::write(fixture.source.join("file.txt"), "after")?;
    git(&fixture.source, &["commit", "-am", "Advance upstream"])?;
    let second_commit = git(&fixture.source, &["rev-parse", "HEAD"])?.parse()?;
    let second =
        pool.acquire_clone_with_shared_objects(ReservationId::generate(), &fixture.repository, &second_commit)?;
    assert_eq!(second.shared_objects.as_ref(), Some(store));
    assert_eq!(fs::read_to_string(second.path.join("file.txt"))?, "after");

    let reopened = SlotPool::open(fixture.config.clone())?;
    assert_eq!(
        reopened.acquire_clone_with_shared_objects(first_id, &fixture.repository, &first_commit)?,
        first
    );
    assert!(matches!(
        reopened.acquire_clone_with_id(first_id, &fixture.repository, &first_commit),
        Err(SlotError::ReservationMismatch)
    ));
    reopened.release(first_id)?;
    assert_eq!(
        git(
            mirror,
            &["show", &format!("refs/trogonai/templates/{first_commit}:file.txt")]
        )?,
        "before"
    );
    assert_eq!(
        git(
            mirror,
            &["show", &format!("refs/trogonai/templates/{second_commit}:file.txt")]
        )?,
        "after"
    );
    assert_eq!(fs::read_to_string(second.path.join("file.txt"))?, "after");
    reopened.release(second.id).map_err(Into::into)
}

#[test]
fn workspace_reservation_lookup_uses_the_original_repository_and_template() -> TestResult {
    let fixture = Fixture::new(1)?;
    let mut config = fixture.config.clone();
    let same_remote = "same-remote".parse()?;
    let upstream = fixture.source.to_str().ok_or("upstream path not UTF-8")?;
    config.repositories.insert(same_remote, upstream.parse()?);
    let pool = SlotPool::initialize(config.clone())?;
    let reservation = pool.acquire(&fixture.repository, &"main".parse()?, None)?;
    let matches = |pool: &SlotPool, id, repo: &RepositoryId, remote| {
        pool.matches_workspace_reservation(&reservation.path, id, repo, remote)
    };
    assert!(matches(&pool, reservation.id, &fixture.repository, upstream)?);
    assert!(!matches(
        &pool,
        ReservationId::generate(),
        &fixture.repository,
        upstream
    )?);
    assert!(!matches(&pool, reservation.id, &"same-remote".parse()?, upstream)?);

    let other_remote = fixture._temp.path().join("other-upstream");
    let other_remote = other_remote.to_str().ok_or("other upstream path not UTF-8")?;
    config
        .repositories
        .insert(fixture.repository.clone(), other_remote.parse()?);
    let changed = SlotPool::open(config)?;
    assert!(!matches(&changed, reservation.id, &fixture.repository, other_remote)?);

    pool.release(reservation.id)?;
    let detached = pool.acquire_clone_with_id(ReservationId::generate(), &fixture.repository, &reservation.commit)?;
    assert_eq!(detached.path, reservation.path);
    assert!(!matches(&pool, reservation.id, &fixture.repository, upstream)?);
    assert!(!matches(&pool, detached.id, &fixture.repository, upstream)?);
    pool.release(detached.id)?;
    Ok(())
}

#[test]
fn acquires_independent_repositories_and_pins_retries_to_the_original_commit() -> TestResult {
    let fixture = Fixture::new(2)?;
    let pool = SlotPool::initialize(fixture.config.clone())?;
    let grants = pool.granted_directories();
    let main = "main".parse()?;
    let key = ReservationId::generate();
    let first = pool.acquire_with_id(key, &fixture.repository, &main, None)?;
    let second = pool.acquire(&fixture.repository, &main, Some(&"second-workspace".parse()?))?;
    assert_eq!(first.path, grants[0]);
    assert_eq!(second.path, grants[1]);
    assert_eq!(first.commit, second.commit);
    assert!(first.path.join(".git").is_dir());
    assert!(second.path.join(".git").is_dir());
    assert_ne!(
        fs::metadata(first.path.join(".git"))?.ino(),
        fs::metadata(second.path.join(".git"))?.ino()
    );
    assert_eq!(git(&second.path, &["branch", "--show-current"])?, "second-workspace");
    assert_eq!(git(&second.path, &["rev-parse", "HEAD"])?, second.commit.to_string());
    assert!(git(&second.path, &["status", "--porcelain", "--untracked-files=all"])?.is_empty());
    assert_eq!(fs::read_link(first.path.join("tracked-link"))?, Path::new("file.txt"));
    assert!(git(&first.path, &["remote"])?.is_empty());
    assert!(matches!(
        pool.acquire(&fixture.repository, &main, None),
        Err(SlotError::Exhausted)
    ));

    fs::write(first.path.join("file.txt"), "agent edit")?;
    assert_eq!(fs::read_to_string(second.path.join("file.txt"))?, "before");
    fs::write(fixture.source.join("file.txt"), "after")?;
    git(&fixture.source, &["commit", "-am", "Move branch"])?;
    let reopened = SlotPool::open(fixture.config.clone())?;
    assert_eq!(reopened.acquire_with_id(key, &fixture.repository, &main, None)?, first);
    assert!(matches!(
        reopened.acquire_with_id(key, &fixture.repository, &"HEAD".parse()?, None),
        Err(SlotError::ReservationMismatch),
    ));

    pool.release(second.id)?;
    let newer = pool.acquire(&fixture.repository, &main, None)?;
    assert_eq!(newer.path, second.path);
    assert_ne!(newer.commit, first.commit);
    assert_eq!(fs::read_to_string(newer.path.join("file.txt"))?, "after");
    assert_eq!(fs::read_to_string(first.path.join("file.txt"))?, "agent edit");
    pool.release(first.id)?;
    pool.release(newer.id)?;
    Ok(())
}

#[test]
fn pinned_clone_stays_detached_with_an_exact_credential_free_origin() -> TestResult {
    let fixture = Fixture::new(1)?;
    let pool = SlotPool::initialize(fixture.config.clone())?;
    let commit = git(&fixture.source, &["rev-parse", "HEAD"])?.parse()?;
    let id = ReservationId::generate();
    let reserved = pool.acquire_clone_with_id(id, &fixture.repository, &commit)?;

    assert!(git(&reserved.path, &["branch", "--show-current"])?.is_empty());
    assert_eq!(git(&reserved.path, &["rev-parse", "HEAD"])?, commit.to_string());
    assert_eq!(
        git(&reserved.path, &["remote", "get-url", "origin"])?,
        fixture.source.to_str().ok_or("fixture path is not UTF-8")?
    );
    assert!(
        git(&reserved.path, &["status", "--porcelain"])?.is_empty(),
        "a fresh managed clone must be clean"
    );

    let reopened = SlotPool::open(fixture.config.clone())?;
    assert_eq!(
        reopened.acquire_clone_with_id(id, &fixture.repository, &commit)?,
        reserved
    );
    assert!(matches!(
        reopened.acquire_with_id(id, &fixture.repository, &commit.clone().into(), None),
        Err(SlotError::ReservationMismatch)
    ));
    reopened.release(id)?;
    Ok(())
}

#[test]
fn release_waits_for_mount_ownership_and_rejects_stale_reservations() -> TestResult {
    let fixture = Fixture::new(1)?;
    let pool = SlotPool::initialize(fixture.config.clone())?;
    let head = "HEAD".parse()?;
    let first = pool.acquire(&fixture.repository, &head, None)?;
    let wrong_id = ReservationId::generate();
    assert!(matches!(
        pool.hold_for_mount(&first.path, wrong_id),
        Err(SlotError::ReservationMismatch)
    ));
    let guard = pool.hold_for_mount(&first.path, first.id)?;
    assert!(matches!(
        pool.hold_for_mount(&first.path, first.id),
        Err(SlotError::Busy)
    ));
    assert!(matches!(pool.release(first.id), Err(SlotError::Busy)));

    let vm = File::open(&first.path)?;
    FileExt::lock_shared(&vm)?;
    drop(guard);
    assert!(matches!(pool.release(first.id), Err(SlotError::Busy)));
    drop(vm);
    let link = first.path.join("untracked");
    symlink(&fixture.source, &link)?;
    pool.release(first.id)?;
    assert!(fixture.source.join("file.txt").is_file());
    assert!(first.path.read_dir()?.next().is_none());
    let second = pool.acquire(&fixture.repository, &head, None)?;
    assert_eq!(second.path, first.path);
    assert_ne!(second.id, first.id);
    assert!(matches!(
        pool.hold_for_mount(&second.path, first.id),
        Err(SlotError::ReservationMismatch)
    ));
    assert!(matches!(
        pool.acquire_with_id(first.id, &fixture.repository, &head, None),
        Err(SlotError::Released),
    ));
    pool.release(first.id)?;
    assert_eq!(pool.status()?[0].status, SlotStatus::Ready);
    pool.release(second.id)?;
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn an_apfs_generation_yields_its_index_witness_only_to_its_first_holder() -> TestResult {
    let mut fixture = Fixture::new(1)?;
    git(&fixture.source, &["rm", "tracked-link"])?;
    git(&fixture.source, &["commit", "-m", "Regular files only"])?;
    fixture.config.prepare_git_index = true;
    let pool = SlotPool::initialize(fixture.config.clone())?;
    let head = "HEAD".parse()?;
    let reservation = pool.acquire(&fixture.repository, &head, None)?;
    let wrong = ReservationId::generate();
    assert!(matches!(
        pool.hold_for_mount(&reservation.path, wrong),
        Err(SlotError::ReservationMismatch)
    ));
    let mut guard = pool.hold_for_mount(&reservation.path, reservation.id)?;
    assert!(guard.take_index_witness().is_some());
    assert!(guard.take_index_witness().is_none());
    drop(guard);
    let reopened = SlotPool::open(fixture.config)?;
    assert!(
        reopened
            .hold_for_mount(&reservation.path, reservation.id)?
            .take_index_witness()
            .is_none()
    );
    reopened.release(reservation.id)?;

    let edited = reopened.acquire(&fixture.repository, &head, None)?;
    fs::write(edited.path.join("file.txt"), "edited")?;
    assert!(
        reopened
            .hold_for_mount(&edited.path, edited.id)?
            .take_index_witness()
            .is_none()
    );
    reopened.release(edited.id)?;
    Ok(())
}

#[test]
fn replaced_directory_is_left_untouched_for_operator_recovery() -> TestResult {
    let fixture = Fixture::new(1)?;
    let pool = SlotPool::initialize(fixture.config.clone())?;
    let reservation = pool.acquire(&fixture.repository, &"HEAD".parse()?, None)?;
    let original = fixture.config.root.join("original");
    fs::rename(&reservation.path, &original)?;
    fs::DirBuilder::new().mode(0o700).create(&reservation.path)?;
    let proof = reservation.path.join("retained");
    fs::write(&proof, "replacement directory")?;

    let identity = |path: &Path| {
        fs::metadata(path).map(|metadata| (metadata.dev(), metadata.ino(), metadata.uid(), metadata.mode()))
    };
    let released = pool.release(reservation.id);
    assert!(
        matches!(&released, Err(SlotError::DirectoryChanged(_))),
        "release returned {released:?}; original (dev, ino, uid, mode)={:?}; replacement={:?}",
        identity(&original),
        identity(&reservation.path)
    );
    let mounted = pool.hold_for_mount(&reservation.path, reservation.id).map(|_| ());
    assert!(
        matches!(&mounted, Err(SlotError::DirectoryChanged(_))),
        "hold_for_mount returned {mounted:?}; original (dev, ino, uid, mode)={:?}; replacement={:?}",
        identity(&original),
        identity(&reservation.path)
    );
    assert!(proof.is_file());
    assert!(original.join(".git").is_dir());
    Ok(())
}
