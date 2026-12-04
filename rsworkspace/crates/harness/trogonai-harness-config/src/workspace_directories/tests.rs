use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;
use crate::settings_patch::OpenMode;
use crate::settings_store::{PrimaryLoad, StoreHost};

/// The workspace every command here is run from.
const WORKSPACE: &str = "/work/repo";

/// A machine where nothing waits and nothing is unpredictable.
fn host() -> StoreHost {
    let clock = FixedClock::new();
    StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

/// A writable store over a profile holding this settings file.
fn profile_holding(text: &str) -> Store {
    let home = MemoryPrivateDir::new();
    home.put_file("settings.json", text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    block_on(Store::open(
        home,
        "/home/ada/.trogonai-agent",
        OpenMode::Writable,
        host(),
    ))
    .expect("a profile trogonai can write")
}

/// A machine with the workspace and two directories beside it.
fn machine() -> Arc<dyn FileSystem> {
    Arc::new(
        MemoryFileSystem::new()
            .with_directory(WORKSPACE)
            .with_directory("/work/other")
            .with_directory("/work/third"),
    )
}

/// The paths a run in the test workspace reads.
fn paths() -> ConfigPaths {
    ConfigPaths::in_home("/home/ada", WORKSPACE).expect("a workspace root")
}

fn environment() -> MapEnvironment {
    MapEnvironment::new()
}

/// What the settings file holds now.
fn settings_text(store: &Store) -> String {
    match block_on(store.load_primary()).expect("a readable settings file") {
        PrimaryLoad::Valid(bytes) => String::from_utf8(bytes).expect("settings are text"),
        other => panic!("a settings file trogonai could read, not {other:?}"),
    }
}

/// The session and the change a command came to.
fn applied(outcome: CommandOutcome) -> (WorkspaceAccess, Mutation) {
    match outcome {
        CommandOutcome::Applied { access, mutation } => (access, mutation),
        CommandOutcome::Indeterminate(reconciliation) => {
            panic!("a command that landed, not {reconciliation:?}")
        }
    }
}

/// The directories a session reaches, as text.
fn reached(access: &WorkspaceAccess) -> Vec<String> {
    access
        .directories()
        .iter()
        .map(|directory| directory.path().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_directory_a_person_adds_is_both_written_down_and_reached_now() {
    let mut store = profile_holding("{}");
    let paths = paths();
    let commands = WorkspaceDirectories::new(&paths, machine());
    let current = WorkspaceAccess::empty(false);

    let outcome = block_on(commands.execute(
        &environment(),
        &mut store,
        &current,
        &Action::Add(PathBuf::from("/work/other")),
    ))
    .expect("a directory that is there");

    let (access, mutation) = applied(outcome);
    assert_eq!(reached(&access), vec!["/work/other".to_owned()]);
    assert!(mutation.saved_changed());
    assert!(mutation.runtime_changed());
    assert!(
        settings_text(&store).contains("/work/other"),
        "the next launch reads the file, so the file has to name it"
    );
}

#[test]
fn adding_a_directory_a_person_already_saved_is_not_a_second_change() {
    let mut store = profile_holding("{}");
    let paths = paths();
    let commands = WorkspaceDirectories::new(&paths, machine());

    let first = block_on(commands.execute(
        &environment(),
        &mut store,
        &WorkspaceAccess::empty(false),
        &Action::Add(PathBuf::from("/work/other")),
    ))
    .expect("a directory that is there");
    let (current, _) = applied(first);

    let second = block_on(commands.execute(
        &environment(),
        &mut store,
        &current,
        &Action::Add(PathBuf::from("/work/other")),
    ))
    .expect("a directory that is there");

    let (access, mutation) = applied(second);
    assert_eq!(reached(&access), vec!["/work/other".to_owned()]);
    assert!(!mutation.saved_changed());
    assert!(!mutation.runtime_changed());
}

#[test]
fn a_directory_this_session_never_reached_is_refused_before_anything_is_written() {
    let mut store = profile_holding("{}");
    let before = settings_text(&store);
    let paths = paths();
    let commands = WorkspaceDirectories::new(&paths, machine());

    let failure = block_on(commands.execute(
        &environment(),
        &mut store,
        &WorkspaceAccess::empty(false),
        &Action::Remove(PathBuf::from("/work/third")),
    ))
    .expect_err("a directory this session does not reach");

    assert_eq!(failure.phase, FailurePhase::Stage);
    assert_eq!(
        settings_text(&store),
        before,
        "a command trogonai refuses does not touch the file on the way out"
    );
}

#[test]
fn clearing_leaves_a_session_reaching_the_workspace_and_nothing_else() {
    let mut store = profile_holding("{}");
    let paths = paths();
    let commands = WorkspaceDirectories::new(&paths, machine());
    let added = block_on(commands.execute(
        &environment(),
        &mut store,
        &WorkspaceAccess::empty(false),
        &Action::Add(PathBuf::from("/work/other")),
    ))
    .expect("a directory that is there");
    let (current, _) = applied(added);

    let outcome = block_on(commands.execute(&environment(), &mut store, &current, &Action::Clear)).expect("a clear");

    let (access, mutation) = applied(outcome);
    assert!(reached(&access).is_empty());
    assert!(mutation.saved_changed());
    assert!(mutation.runtime_changed());
    assert!(
        !settings_text(&store).contains("/work/other"),
        "what was cleared is not still waiting in the file for the next launch"
    );
}

#[test]
fn a_file_trogonai_cannot_read_back_is_reported_after_the_change_and_not_before() {
    let mut store = profile_holding(r#"{"additional_directories":["/work/third"]}"#);
    let paths = paths();
    let commands = WorkspaceDirectories::new(&paths, machine());

    let failure = block_on(commands.execute(
        &environment(),
        &mut store,
        &WorkspaceAccess::empty(false),
        &Action::Add(PathBuf::from("/work/other")),
    ))
    .expect_err("a file naming directories the wrong way");

    assert_eq!(failure.phase, FailurePhase::Reconcile);
    assert!(matches!(
        failure.error,
        CommandError::Committed(CommittedError::Unusable)
    ));
    assert!(
        settings_text(&store).contains("/work/other"),
        "the change landed, and what trogonai cannot say is what the session reaches now"
    );
}
