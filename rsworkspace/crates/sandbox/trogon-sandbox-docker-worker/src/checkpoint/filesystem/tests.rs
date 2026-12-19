use super::{load_image, save_image};
use crate::stalled_daemon::constants::GIVE_UP;
use crate::stalled_daemon::stalled_docker;
use crate::support_tests::TestResult;

#[tokio::test]
async fn an_image_export_that_stalls_mid_body_fails_naming_the_call() -> TestResult {
    let docker = stalled_docker("head").await?;

    let saved = tokio::time::timeout(GIVE_UP, save_image(&docker, "img:1")).await?;

    assert!(saved.is_err_and(|error| error.to_string().starts_with("export_image sent no data")));
    Ok(())
}

#[tokio::test]
async fn an_image_import_that_stalls_mid_body_fails_naming_the_call() -> TestResult {
    let docker = stalled_docker("{\"stream\":\"working\"}\n").await?;

    let loaded = tokio::time::timeout(GIVE_UP, load_image(&docker, tempfile::tempfile()?)).await?;

    assert!(loaded.is_err_and(|error| error.to_string().starts_with("import_image_stream sent no data")));
    Ok(())
}
