use std::sync::{Arc, Mutex};

use futures_executor::block_on;
use trogonai_harness_contracts::ToolResultStore;
use trogonai_harness_host::memory::SequentialEntropy;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::command_replay::{Capture, ReplaySpoolStore};
use trogonai_harness_types::CommandOutputReplay;

use super::SessionReplayStore;
use crate::result_store::SessionToolResults;

const SESSION: &str = "/home/p/.trogonai-agent/sessions/s1";

fn saved_handle(store: Arc<dyn ReplaySpoolStore>, output: &[u8]) -> Option<String> {
    block_on(async {
        let mut capture = Capture::new(1024, Some(store));
        capture.append_accepted(Stream::Stdout, output).await;
        let replay = capture.retain().await;
        capture.release_retained().await;
        match replay {
            Some(CommandOutputReplay::Available(descriptor)) => Some(descriptor.handle),
            _ => None,
        }
    })
}

#[test]
fn a_saved_command_output_reads_back_through_the_sessions_tool_results() {
    let root = MemoryPrivateDir::new();
    let store = SessionReplayStore::of(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        SESSION,
        Arc::new(SequentialEntropy::new()),
    );
    let handle = saved_handle(Arc::new(store), b"line one\nline two\n").expect("the output is saved");

    let results = SessionToolResults::new(Arc::clone(&root) as Arc<dyn PrivateDirHandle>, SESSION);
    let found = block_on(results.search(&handle, "two")).expect("the handle opens");
    assert!(found.contains("line two"), "{found}");
}

#[test]
fn with_no_session_open_nothing_is_saved_and_no_handle_is_named() {
    let store = SessionReplayStore::following(Arc::new(Mutex::new(None)), Arc::new(SequentialEntropy::new()));
    assert_eq!(saved_handle(Arc::new(store), b"printed\n"), None);
}
