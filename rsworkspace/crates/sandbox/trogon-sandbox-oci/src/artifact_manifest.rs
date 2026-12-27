use oci_client::manifest::OciDescriptor;
use trogon_sandbox_contract::OciArtifactRef;

use crate::ManifestSummary;

/// An artifact manifest read once, from which its layers can be pulled without reading the manifest again.
#[derive(Debug, Clone)]
pub struct ArtifactManifest {
    target: OciArtifactRef,
    summary: ManifestSummary,
    layers: Vec<OciDescriptor>,
}

impl ArtifactManifest {
    pub(crate) fn new(target: OciArtifactRef, summary: ManifestSummary, layers: Vec<OciDescriptor>) -> Self {
        Self {
            target,
            summary,
            layers,
        }
    }

    pub fn target(&self) -> &OciArtifactRef {
        &self.target
    }

    pub fn summary(&self) -> &ManifestSummary {
        &self.summary
    }

    pub(crate) fn layer(&self, index: usize) -> Option<&OciDescriptor> {
        self.layers.get(index)
    }
}
