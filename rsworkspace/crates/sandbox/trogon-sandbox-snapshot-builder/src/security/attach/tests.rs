//! Runs a registry container through Docker, so it is ignored by default:
//!
//! ```text
//! cargo test -p trogon-sandbox-snapshot-builder --lib security::attach -- --ignored
//! ```

use trogon_sandbox_contract::ArtifactType;

use super::{attach_sbom, attach_scan_report};

#[path = "../../../tests/support/registry.rs"]
mod registry;
use registry::Registry;

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

const REPOSITORY: &str = "snapshots/security/attach";

#[tokio::test]
#[ignore = "requires docker to run a registry container"]
async fn a_rerun_pipeline_attaches_each_report_once() -> Boxed<()> {
    let registry = Registry::start().await?;
    let oci = registry.client()?;
    let subject = registry.push_snapshot(REPOSITORY, &Default::default()).await?;

    // A release delivered again reruns the pipeline, and each run's reports differ.
    attach_scan_report(&oci, &subject, br#"{"run":1}"#).await?;
    attach_sbom(&oci, &subject, br#"{"run":1}"#).await?;
    attach_scan_report(&oci, &subject, br#"{"run":2}"#).await?;
    attach_sbom(&oci, &subject, br#"{"run":2}"#).await?;

    let mut kinds: Vec<_> = oci
        .list_referrers(&subject)
        .await?
        .into_iter()
        .map(|referrer| referrer.artifact_type.media_type().to_string())
        .collect();
    kinds.sort();
    let mut expected = vec![
        ArtifactType::ScanReportV1.media_type().to_string(),
        ArtifactType::SbomV1.media_type().to_string(),
    ];
    expected.sort();
    assert_eq!(kinds, expected);
    Ok(())
}
