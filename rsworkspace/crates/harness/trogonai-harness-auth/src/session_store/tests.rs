use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::{Credential, UnixMillis};

use super::*;
use crate::session::ISSUER;

/// A clock that only moves when something waits.
#[derive(Default)]
struct FakeTime {
    elapsed: Mutex<Duration>,
}

impl Clock for FakeTime {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + self.elapsed()
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().expect("no test panics holding this")
    }
}

#[async_trait]
impl Timer for FakeTime {
    async fn sleep(&self, duration: Duration) {
        *self.elapsed.lock().expect("no test panics holding this") += duration;
    }
}

fn store(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let time = Arc::new(FakeTime::default());
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::clone(&time) as Arc<dyn Clock>,
        time as Arc<dyn Timer>,
    )
}

fn session() -> Session {
    Session {
        issuer: ISSUER.to_owned(),
        client_id: "client".to_owned(),
        access_token: Credential::new("access").expect("a non-empty token"),
        refresh_token: Credential::new("refresh").expect("a non-empty token"),
        expires_at: UnixMillis::new(1),
        scope: "openid offline_access".to_owned(),
        token_type: "Bearer".to_owned(),
        team_slug: None,
        team_id: None,
    }
}

#[test]
fn a_session_saved_under_the_lock_is_the_session_that_is_read_back() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);

    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");

    assert_eq!(block_on(store.read()), Some(session()));
}

#[test]
fn signing_in_for_the_first_time_makes_the_profile_directory_private() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);

    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");

    assert!(home.names().contains(&Profile::DIR_NAME.to_owned()));
    let profile = block_on(store.home.handle().open_child_dir(&store.profile))
        .expect("an open home")
        .expect("the directory that was just made");
    assert!(
        block_on(profile.stat())
            .expect("a directory that is there")
            .is_private_dir()
    );
}

#[test]
fn nobody_who_has_never_signed_in_has_a_session() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);

    assert_eq!(block_on(store.read()), None);
    assert!(
        block_on(store.begin_existing(&CancelToken::new()))
            .expect("no directory is not a failure")
            .is_none()
    );
    assert!(home.names().is_empty(), "reading made a directory");
}

#[test]
fn an_auth_file_somebody_else_can_read_is_not_a_session() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    let record = session().encode();
    profile.put_file(Profile::AUTH_FILE, record.expose().to_vec(), Mode::new(0o644));

    assert_eq!(block_on(store(&home).read()), None);
}

#[test]
fn an_auth_file_its_owner_has_made_read_only_is_still_a_session() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    let record = session().encode();
    profile.put_file(Profile::AUTH_FILE, record.expose().to_vec(), Mode::new(0o400));

    assert_eq!(block_on(store(&home).read()), Some(session()));
}

#[test]
fn a_file_that_is_not_a_session_leaves_the_person_signed_out() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(Profile::AUTH_FILE, "not json", Mode::PRIVATE_FILE);

    assert_eq!(block_on(store(&home).read()), None);
}

#[test]
fn a_profile_directory_anyone_could_enter_is_made_private_before_it_is_used() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::new(0o755));
    let store = store(&home);

    let mutation = block_on(store.begin_existing(&CancelToken::new()))
        .expect("a writable directory")
        .expect("the directory that is there");
    block_on(mutation.save(&session())).expect("a writable directory");

    assert!(
        block_on(profile.stat())
            .expect("a directory that is there")
            .is_private_dir()
    );
}

#[test]
fn a_profile_directory_that_cannot_be_made_private_is_not_written_to() {
    let home = MemoryPrivateDir::new();
    home.put_dir(Profile::DIR_NAME, Mode::new(0o755));
    home.faults().refuse_permissions();

    assert_eq!(
        block_on(store(&home).begin_existing(&CancelToken::new())).err(),
        Some(StoreError::Profile(DurableError::PermissionsUnsupported)),
    );
}

#[test]
fn a_mutation_reads_the_session_it_is_about_to_replace() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    let record = session().encode();
    profile.put_file(Profile::AUTH_FILE, record.expose().to_vec(), Mode::PRIVATE_FILE);
    let store = store(&home);

    let mutation = block_on(store.begin_existing(&CancelToken::new()))
        .expect("a writable directory")
        .expect("the directory that is there");
    assert_eq!(block_on(mutation.load()), Ok(Some(session())));

    let mut renewed = session();
    renewed.access_token = Credential::new("renewed").expect("a non-empty token");
    block_on(mutation.save(&renewed)).expect("a writable directory");
    drop(mutation);

    assert_eq!(block_on(store.read()), Some(renewed));
}

#[test]
fn the_second_trogonai_signing_in_at_the_same_moment_is_told_to_wait_its_turn() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(LOCK_FILE_NAME, "", Mode::PRIVATE_FILE);
    profile.hold_lock(LOCK_FILE_NAME);

    assert_eq!(
        block_on(store(&home).begin(&CancelToken::new())).err(),
        Some(StoreError::Locked(LockError::Busy)),
    );
}

#[test]
fn signing_out_says_whether_there_was_a_session_to_sign_out_of() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");

    let mutation = block_on(store.begin(&CancelToken::new())).expect("a writable home");
    assert_eq!(block_on(mutation.delete()), Ok(DeleteOutcome::Deleted));
    assert_eq!(block_on(mutation.delete()), Ok(DeleteOutcome::Missing));
    assert_eq!(block_on(store.read()), None);
}

#[test]
fn a_removal_that_may_not_survive_a_crash_is_reported_rather_than_assumed() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(Profile::AUTH_FILE, "{}", Mode::PRIVATE_FILE);
    let store = store(&home);

    let mutation = block_on(store.begin_existing(&CancelToken::new()))
        .expect("a writable directory")
        .expect("the directory that is there");
    home.faults().fail_dir_sync();

    assert_eq!(block_on(mutation.delete()), Ok(DeleteOutcome::DeletedNotDurable),);
    assert!(!profile.names().contains(&Profile::AUTH_FILE.to_owned()));
}

#[test]
fn a_save_that_does_not_land_leaves_the_session_that_was_there() {
    let home = MemoryPrivateDir::new();
    let store = store(&home);
    block_on(store.save_new(&session(), &CancelToken::new())).expect("a writable home");

    let mutation = block_on(store.begin(&CancelToken::new())).expect("a writable home");
    home.faults().fail_rename();
    let mut renewed = session();
    renewed.access_token = Credential::new("renewed").expect("a non-empty token");

    assert!(block_on(mutation.save(&renewed)).is_err());
    drop(mutation);
    assert_eq!(block_on(store.read()), Some(session()));
}

#[test]
fn a_session_file_that_cannot_be_read_is_reported_to_whoever_holds_the_lock() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(Profile::AUTH_FILE, "{}", Mode::PRIVATE_FILE);
    let store = store(&home);
    let mutation = block_on(store.begin_existing(&CancelToken::new()))
        .expect("a writable directory")
        .expect("the directory that is there");
    home.faults().fail_reads();

    assert!(matches!(block_on(mutation.load()), Err(StoreError::Unreadable(_)),));
    assert_eq!(block_on(store.read()), None);
}
