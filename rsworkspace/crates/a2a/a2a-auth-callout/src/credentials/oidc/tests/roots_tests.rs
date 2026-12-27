use super::*;
use rcgen::{CertificateParams, KeyPair};

#[test]
fn a_bundle_without_a_usable_certificate_is_rejected() {
    assert!(matches!(OidcRoots::from_pem(b""), Err(OidcRootsError::Empty)));
    assert!(matches!(
        OidcRoots::from_pem(b"-----BEGIN CERTIFICATE-----\n!\n-----END CERTIFICATE-----\n"),
        Err(OidcRootsError::Pem(_))
    ));
}

#[test]
fn a_certificate_bundle_builds_a_client() {
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let roots = OidcRoots::from_pem(certificate.pem().as_bytes()).unwrap();
    assert!(roots.trusted_by(reqwest::Client::builder()).build().is_ok());
}
