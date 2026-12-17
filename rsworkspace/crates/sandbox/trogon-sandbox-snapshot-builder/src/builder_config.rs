use std::num::NonZeroUsize;
use std::sync::Arc;

use trogon_sandbox_oci::RegistryHost;
use trogon_sandbox_protocol::DispatchSigner;

use crate::security::{SbomRequirement, UnscoredFindings};

/// What the builder runs with.
#[derive(Clone)]
pub struct BuilderConfig {
    pub nats_url: String,
    /// NATS user credentials file; unset connects with whatever userinfo `nats_url` carries.
    pub nats_creds_file: Option<std::path::PathBuf>,
    pub default_registry: String,
    pub max_concurrent: NonZeroUsize,
    pub cosign_kms_uri: Option<String>,
    pub scan_cvss_threshold: f64,
    pub require_scan_pass: bool,
    /// Whether vulnerabilities without a CVSS score pass the scan gate.
    pub unscored_findings: UnscoredFindings,
    /// Whether a failed bill of materials fails the pipeline.
    pub sbom: SbomRequirement,
    pub oci_insecure_registries: Vec<RegistryHost>,
    /// Signs the export requests sent to workers. Unset sends them unsigned.
    pub dispatch_signer: Option<Arc<DispatchSigner>>,
}
