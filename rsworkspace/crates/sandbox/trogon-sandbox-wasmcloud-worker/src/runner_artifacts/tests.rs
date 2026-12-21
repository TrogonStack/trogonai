use super::*;

#[tokio::test]
async fn loads_both_components_from_a_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(STDIO_ARTIFACT), b"stdio").expect("write");
    std::fs::write(dir.path().join(RUNNER_ARTIFACT), b"runner").expect("write");
    let artifacts = RunnerArtifacts::load(dir.path()).await.expect("loads");
    assert_eq!(artifacts.stdio(), b"stdio");
    assert_eq!(artifacts.runner(), b"runner");
}

#[tokio::test]
async fn a_missing_file_names_its_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(STDIO_ARTIFACT), b"stdio").expect("write");
    let err = RunnerArtifacts::load(dir.path()).await.expect_err("missing runner");
    let RunnerArtifactsError::Read { path, .. } = err;
    assert!(path.ends_with(RUNNER_ARTIFACT));
}
