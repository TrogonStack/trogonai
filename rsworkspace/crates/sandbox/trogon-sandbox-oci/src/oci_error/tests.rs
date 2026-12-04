use oci_client::errors::{OciDistributionError, OciEnvelope};

use super::OciError;

fn server_error(code: u16) -> OciDistributionError {
    OciDistributionError::ServerError {
        code,
        url: "https://registry.invalid/v2/".into(),
        message: "boom".into(),
    }
}

#[test]
fn distribution_errors_map_to_the_matching_variant() {
    let url = || "https://registry.invalid/v2/".to_string();
    assert!(matches!(
        OciError::from(OciDistributionError::ImageManifestNotFoundError("x".into())),
        OciError::NotFound(_)
    ));
    assert!(matches!(
        OciError::from(OciDistributionError::RegistryError {
            envelope: OciEnvelope { errors: Vec::new() },
            url: url()
        }),
        OciError::NotFound(_)
    ));
    assert!(matches!(
        OciError::from(OciDistributionError::UnauthorizedError { url: url() }),
        OciError::Unauthorized(_)
    ));
    assert!(matches!(
        OciError::from(OciDistributionError::AuthenticationFailure("x".into())),
        OciError::Unauthorized(_)
    ));
    assert!(matches!(
        OciError::from(OciDistributionError::UnsupportedMediaTypeError("x".into())),
        OciError::UnsupportedMediaType(message) if message == "x"
    ));
    assert!(matches!(OciError::from(server_error(404)), OciError::NotFound(_)));
    assert!(matches!(OciError::from(server_error(401)), OciError::Unauthorized(_)));
    assert!(matches!(OciError::from(server_error(403)), OciError::Unauthorized(_)));
    assert!(matches!(
        OciError::from(server_error(500)),
        OciError::RegistryRejected(message) if message == "HTTP 500: boom"
    ));
    assert!(matches!(
        OciError::from(OciDistributionError::IoError(std::io::Error::other("x"))),
        OciError::Io(_)
    ));
    assert!(matches!(
        OciError::from(OciDistributionError::GenericError(None)),
        OciError::Network(_)
    ));
}

#[tokio::test]
async fn only_an_unreachable_registry_is_transient() -> Result<(), Box<dyn std::error::Error>> {
    let reference: oci_client::Reference = "127.0.0.1:1/unreachable:latest".parse()?;
    let unreachable = oci_client::Client::default()
        .fetch_manifest_digest(&reference, &oci_client::secrets::RegistryAuth::Anonymous)
        .await
        .err()
        .ok_or("nothing should listen on port 1")?;
    assert!(
        OciError::from(unreachable).is_transient(),
        "a refused connection is transient"
    );
    assert!(!OciError::from(server_error(503)).is_transient());
    assert!(!OciError::from(OciDistributionError::GenericError(None)).is_transient());
    assert!(!OciError::RegistryRejected("manifest serialization failed".into()).is_transient());
    Ok(())
}
