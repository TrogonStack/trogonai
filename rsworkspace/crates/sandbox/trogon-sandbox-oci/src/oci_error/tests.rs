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
        OciError::Unavailable(message) if message == "HTTP 500: boom"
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
    assert!(!OciError::from(OciDistributionError::GenericError(None)).is_transient());
    assert!(!OciError::RegistryRejected("manifest serialization failed".into()).is_transient());
    Ok(())
}

#[test]
fn a_registry_that_may_answer_later_is_unavailable_and_any_other_status_is_a_rejection() {
    for code in [500, 502, 503, 504, 408, 429] {
        let error = OciError::from(server_error(code));
        assert!(
            matches!(error, OciError::Unavailable(_)) && error.is_transient(),
            "HTTP {code}: {error:?}"
        );
    }
    for code in [400, 405, 409, 413, 422] {
        let error = OciError::from(server_error(code));
        assert!(
            matches!(error, OciError::RegistryRejected(_)) && !error.is_transient(),
            "HTTP {code}: {error:?}"
        );
    }
}

#[test]
fn a_bare_status_maps_like_a_server_error() {
    let status = |code| OciError::from_status(code, format!("HTTP {code}"));
    assert!(matches!(status(404), OciError::NotFound(_)));
    for code in [401, 403] {
        assert!(matches!(status(code), OciError::Unauthorized(_)), "HTTP {code}");
    }
    for code in [408, 429, 500, 503] {
        assert!(matches!(status(code), OciError::Unavailable(_)), "HTTP {code}");
    }
    for code in [400, 405, 409] {
        assert!(matches!(status(code), OciError::RegistryRejected(_)), "HTTP {code}");
    }
}

#[test]
fn a_rate_limit_with_an_error_body_is_unavailable() -> Result<(), serde_json::Error> {
    let envelope = |code: &str| -> Result<OciDistributionError, serde_json::Error> {
        Ok(OciDistributionError::RegistryError {
            envelope: serde_json::from_value::<OciEnvelope>(serde_json::json!({
                "errors": [{"code": code, "message": "x"}]
            }))?,
            url: "https://registry.invalid/v2/".into(),
        })
    };
    let limited = OciError::from(envelope("TOOMANYREQUESTS")?);
    assert!(
        matches!(limited, OciError::Unavailable(_)) && limited.is_transient(),
        "{limited:?}"
    );
    let unknown = OciError::from(envelope("MANIFEST_UNKNOWN")?);
    assert!(
        matches!(unknown, OciError::NotFound(_)) && !unknown.is_transient(),
        "{unknown:?}"
    );
    Ok(())
}
