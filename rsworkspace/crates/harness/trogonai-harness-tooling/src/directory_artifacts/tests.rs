use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem};

use super::*;

fn pid(raw: i32) -> ProcessId {
    ProcessId::new(raw).expect("a positive number is a process id")
}

#[test]
fn a_run_given_nowhere_of_its_own_writes_under_its_own_process_id() {
    assert_eq!(
        fallback_artifact_dir(Some("/scratch"), pid(4213)),
        "/scratch/trogonai-command-output/4213"
    );
}

#[test]
fn a_machine_that_names_no_temporary_directory_still_has_one() {
    assert_eq!(fallback_artifact_dir(None, pid(7)), "/tmp/trogonai-command-output/7");
}

#[test]
fn the_three_files_of_one_run_share_everything_but_their_ending() {
    let stem = "trogonai-command-1-2";
    assert_eq!(
        artifact_path("/out", stem, ARTIFACT_LOG_SUFFIX),
        "/out/trogonai-command-1-2.log"
    );
    assert_eq!(
        artifact_path("/out", stem, ARTIFACT_STDOUT_SUFFIX),
        "/out/trogonai-command-1-2.stdout.log"
    );
    assert_eq!(
        artifact_path("/out", stem, ARTIFACT_STDERR_SUFFIX),
        "/out/trogonai-command-1-2.stderr.log"
    );
}

#[test]
fn what_a_command_wrote_is_kept_apart_as_well_as_together() {
    futures_executor::block_on(async {
        let fs = MemoryFileSystem::new();
        let clock = FixedClock::new();
        let tracer = Tracer::disabled();
        let store = DirectoryArtifacts::under(&fs, &clock, &tracer, "/out".to_owned());

        let mut artifact = store.create().await.expect("the directory was writable");
        artifact
            .append(Stream::Stdout, b"one")
            .await
            .expect("the file was open");
        artifact
            .append(Stream::Stderr, b"two")
            .await
            .expect("the file was open");
        let files = artifact.settle().await.expect("nothing had to be renamed");

        assert_eq!(
            fs.read(Path::new(&files.output_file)).await.expect("the run wrote it"),
            b"onetwo"
        );
        assert_eq!(
            fs.read(Path::new(&files.stdout_file)).await.expect("the run wrote it"),
            b"one"
        );
        assert_eq!(
            fs.read(Path::new(&files.stderr_file)).await.expect("the run wrote it"),
            b"two"
        );
    });
}

#[test]
fn a_run_whose_own_directory_refuses_it_still_keeps_its_output() {
    futures_executor::block_on(async {
        let fs = MemoryFileSystem::new();
        fs.write(Path::new("/taken"), b"a file, not a directory")
            .await
            .expect("the memory filesystem took it");
        let clock = FixedClock::new();
        let tracer = Tracer::disabled();
        let store =
            DirectoryArtifacts::under(&fs, &clock, &tracer, "/out".to_owned()).preferring("/taken/inner".to_owned());

        let artifact = store.create().await.expect("the fallback was writable");
        let files = artifact.settle().await.expect("nothing had to be renamed");

        assert!(files.output_file.starts_with("/out/trogonai-command-"));
    });
}

#[test]
fn nothing_written_is_nothing_to_write() {
    futures_executor::block_on(async {
        let fs = MemoryFileSystem::new();
        let clock = FixedClock::new();
        let tracer = Tracer::disabled();
        let store = DirectoryArtifacts::under(&fs, &clock, &tracer, "/out".to_owned());

        let mut artifact = store.create().await.expect("the directory was writable");
        artifact
            .append(Stream::Stdout, b"")
            .await
            .expect("nothing to do is not a failure");
        let files = artifact.settle().await.expect("nothing had to be renamed");

        assert!(
            fs.read(Path::new(&files.stdout_file))
                .await
                .expect("the file was made")
                .is_empty()
        );
    });
}
