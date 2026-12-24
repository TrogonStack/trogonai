use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{Mode, PrivateStore};

use crate::layout::WorkspaceRoot;
use crate::log_markers::OpenMode;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;
use crate::store::SessionStore;

use super::*;

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> crate::durable_state::DurableSessionPreferences {
        crate::durable_state::DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: trogonai_harness_types::ModelId::new("r-model").expect("a model name"),
            effort: trogonai_harness_types::config::ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn other_workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/other-workspace").expect("an absolute root")
}

fn home() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn store_over(home: &Arc<MemoryPrivateDir>, workspace: WorkspaceRoot, mode: OpenMode) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a sessions root");
    SessionStore::new(root, workspace, Arc::new(Settings))
}

#[test]
fn a_remembered_selection_is_the_id_followed_by_a_newline() {
    assert_eq!(
        parse_remembered_session_id(b"r-session\n"),
        Ok(SessionId::new("r-session").expect("a session name"))
    );
}

#[test]
fn a_remembered_selection_must_be_unambiguous() {
    for bytes in [
        &b""[..],
        b"\n",
        b"../other\n",
        b"r-session",
        b"one\ntwo\n",
        b"one\r\n",
        b" one\n",
    ] {
        assert_eq!(parse_remembered_session_id(bytes), Err(InvalidRememberedSessionError));
    }
    let mut bytes = [0u8; 257];
    bytes.fill(b'a');
    bytes[255] = b'\n';
    assert_eq!(
        parse_remembered_session_id(&bytes[..256]).map(|id| id.as_str().len()),
        Ok(255)
    );
    assert_eq!(parse_remembered_session_id(&bytes), Err(InvalidRememberedSessionError));
}

#[test]
fn a_remembered_selection_is_written_as_the_id_followed_by_a_newline() {
    let id = SessionId::new("s1").expect("a session name");
    let bytes = format_remembered_session_id(&id).expect("a remembered selection");
    assert_eq!(parse_remembered_session_id(&bytes), Ok(id));
}

#[test]
fn a_remembered_selection_is_private_to_each_workspace() {
    let (dir, home) = home();
    let store = store_over(&dir, workspace(), OpenMode::Writable);

    assert_eq!(block_on(store.read_remembered_session_id(&home)), Ok(None));
    block_on(store.remember_session_id(&home, &SessionId::new("first").expect("a session")))
        .expect("a remembered selection");
    block_on(store.remember_session_id(&home, &SessionId::new("second").expect("a session")))
        .expect("a remembered selection");

    let reader = store_over(&dir, workspace(), OpenMode::ReadOnly);
    assert_eq!(
        block_on(reader.read_remembered_session_id(&home)),
        Ok(Some(SessionId::new("second").expect("a session")))
    );
    assert_eq!(
        block_on(reader.remember_session_id(&home, &SessionId::new("third").expect("a session"))),
        Err(RememberedSessionError::ReadOnly)
    );

    let other = store_over(&dir, other_workspace(), OpenMode::ReadOnly);
    assert_eq!(block_on(other.read_remembered_session_id(&home)), Ok(None));

    let continue_dir = block_on(open_remembered_directory(&home, false))
        .expect("a continue directory")
        .expect("the continue directory is there");
    let name = remembered_session_filename(&workspace());
    let stat = block_on(continue_dir.handle().stat_child(&name))
        .expect("a stat")
        .expect("the remembered file is there");
    assert_eq!(stat.mode.bits(), Mode::PRIVATE_FILE.bits());

    let file = block_on(continue_dir.handle().open_child_file(&name))
        .expect("an open")
        .expect("the remembered file is there");
    block_on(file.set_permissions(Mode::new(0o400))).expect("permissions required by the fixture");
    assert!(matches!(
        block_on(store.remember_session_id(&home, &SessionId::new("third").expect("a session"))),
        Err(RememberedSessionError::Replace)
    ));
    block_on(file.set_permissions(Mode::PRIVATE_FILE)).expect("writable again");

    assert_eq!(
        block_on(reader.read_remembered_session_id(&home)),
        Ok(Some(SessionId::new("second").expect("a session")))
    );

    block_on(continue_dir.replace(&name, b" ../escape\n")).expect("invalid bytes on disk");
    assert_eq!(
        block_on(store.read_remembered_session_id(&home)),
        Err(RememberedSessionError::Invalid(InvalidRememberedSessionError))
    );
}

#[test]
fn a_remembered_selection_reader_keeps_the_version_it_opened() {
    let (dir, home) = home();
    let store = store_over(&dir, workspace(), OpenMode::Writable);
    block_on(store.remember_session_id(&home, &SessionId::new("before").expect("a session")))
        .expect("a remembered selection");

    let continue_dir = block_on(open_remembered_directory(&home, false))
        .expect("a continue directory")
        .expect("the continue directory is there");
    let name = remembered_session_filename(&workspace());
    let mut opened = block_on(continue_dir.handle().open_child_file(&name))
        .expect("an open")
        .expect("the remembered file is there");

    block_on(store.remember_session_id(&home, &SessionId::new("after").expect("a session"))).expect("a replacement");

    let prior = block_on(read_remembered_session_file(opened.as_mut())).expect("what was open");
    assert_eq!(prior.as_str(), "before");
    assert_eq!(
        block_on(store.read_remembered_session_id(&home)),
        Ok(Some(SessionId::new("after").expect("a session")))
    );
}
