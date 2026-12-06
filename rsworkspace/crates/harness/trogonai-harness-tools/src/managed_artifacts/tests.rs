use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

fn session() -> Arc<MemoryPrivateDir> {
    MemoryPrivateDir::new()
}

#[test]
fn what_a_command_wrote_is_filed_under_the_digest_of_what_it_wrote() {
    futures_executor::block_on(async {
        let root = session();
        let clock = FixedClock::new();
        let tracer = Tracer::disabled();
        let store = ManagedArtifacts::of(Arc::clone(&root) as Arc<_>, "/s", &clock, &tracer);

        let mut artifact = store.create().await.expect("the session took it");
        artifact
            .append(Stream::Stdout, b"one")
            .await
            .expect("the file was open");
        artifact
            .append(Stream::Stderr, b"two")
            .await
            .expect("the file was open");
        let files = artifact.settle().await.expect("the rename landed");

        let sealed = ArtifactHandle::new(
            files
                .output_file
                .rsplit('/')
                .next()
                .expect("a path has a last segment")
                .to_owned(),
            ARTIFACT_LOG_SUFFIX,
        )
        .expect("the combined file keeps its suffix");
        assert!(sealed.matches_digest(&trogonai_harness_types::ContentHash::of(b"onetwo")));
    });
}

#[test]
fn the_two_streams_are_kept_apart_as_well_as_together() {
    futures_executor::block_on(async {
        let root = session();
        let clock = FixedClock::new();
        let tracer = Tracer::disabled();
        let store = ManagedArtifacts::of(Arc::clone(&root) as Arc<_>, "/s", &clock, &tracer);

        let mut artifact = store.create().await.expect("the session took it");
        artifact
            .append(Stream::Stdout, b"out")
            .await
            .expect("the file was open");
        artifact
            .append(Stream::Stderr, b"err")
            .await
            .expect("the file was open");
        let files = artifact.settle().await.expect("the rename landed");

        assert!(files.stdout_file.ends_with(ARTIFACT_STDOUT_SUFFIX));
        assert!(files.stderr_file.ends_with(ARTIFACT_STDERR_SUFFIX));
    });
}

#[test]
fn a_name_the_session_already_holds_is_nowhere_to_put_output() {
    futures_executor::block_on(async {
        let root = session();
        let clock = FixedClock::new();
        let tracer = Tracer::disabled();
        let store = ManagedArtifacts::of(Arc::clone(&root) as Arc<_>, "/s", &clock, &tracer);
        let mut capability = SessionChildCapability::init(Arc::clone(&root) as Arc<_>, "/s", Mode::Writable)
            .await
            .expect("the directory is trogonai's own");
        let taken = ArtifactNames::under(&artifact_stem(&clock)).expect("valid names");
        capability
            .create_exclusive_file(KIND, &taken.output)
            .await
            .expect("nothing was there yet");

        let refused = store.create().await;

        assert!(matches!(refused, Err(ArtifactError::Unavailable(_))));
    });
}
