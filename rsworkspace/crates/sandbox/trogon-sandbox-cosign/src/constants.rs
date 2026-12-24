use std::time::Duration;

pub const COSIGN_SIMPLE_SIGNING_MEDIA_TYPE: &str = "application/vnd.dev.cosign.simplesigning.v1+json";
pub(crate) const SIGSTORE_SIGNATURE_ANNOTATION: &str = "dev.sigstore.cosign.signature";
/// How long fetching the signature of one snapshot may take in total. Signatures are a few small
/// documents, so this is far above what a working registry needs.
pub(crate) const VERIFY_DEADLINE: Duration = Duration::from_secs(120);
