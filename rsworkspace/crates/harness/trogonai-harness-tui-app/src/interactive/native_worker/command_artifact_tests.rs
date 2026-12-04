//! Tests for native worker command artifacts.

use super::*;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_tooling::command_artifact::{ArtifactError, CommandArtifacts};
use trogonai_harness_tooling::command_output::Stream;

fn captured(directory: Arc<dyn PrivateDirHandle>) -> SessionCommandArtifacts {
    SessionCommandArtifacts {
        owner: Ok(ArtifactOwner {
            directory,
            display_path: "/original".into(),
        }),
        clock: Arc::new(FixedClock::new()),
        tracer: Arc::new(Tracer::disabled()),
    }
}

#[test]
fn a_missing_captured_session_never_falls_back_to_ambient_storage() {
    let store = SessionCommandArtifacts::capture(
        &Mutex::new(None),
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    );
    assert!(matches!(block_on(store.create()), Err(ArtifactError::Unavailable(_))));
}

#[test]
fn a_failed_artifact_sync_cannot_advertise_a_settled_output_file() {
    block_on(async {
        let directory = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let store = captured(Arc::clone(&directory) as Arc<_>);
        let mut artifact = store.create().await.unwrap();
        artifact.append(Stream::Stdout, b"not durable").await.unwrap();
        directory.faults().fail_file_sync();
        assert!(matches!(artifact.settle().await, Err(ArtifactError::Failed(_))));
    });
}
