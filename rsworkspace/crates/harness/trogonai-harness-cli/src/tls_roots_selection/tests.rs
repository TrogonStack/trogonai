//! Unit tests for the `tls_roots_selection` module.

use std::path::PathBuf;

use trogonai_harness_host::MapEnvironment;

use super::*;

/// A file outside the test's control is never read: each test writes its
/// own under a fresh temporary directory.
struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("trogonai-tls-roots-selection-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str, contents: &[u8]) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path.display().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A self-signed CA, PEM-encoded.
fn ca_pem() -> String {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key = rcgen::KeyPair::generate().unwrap();
    params.self_signed(&key).unwrap().pem()
}

#[test]
fn nothing_set_selects_no_extra_roots() {
    assert!(resolve(&MapEnvironment::new()).unwrap().is_none());
}

#[test]
fn the_trogonai_variable_wins_over_ssl_cert_file() {
    let scratch = Scratch::new("wins");
    let good = scratch.file("good.pem", ca_pem().as_bytes());
    let environment = MapEnvironment::new()
        .with(VARIABLE, good.clone())
        .with(FALLBACK_VARIABLE, "/nonexistent/should-not-be-read.pem");
    let selected = resolve(&environment).unwrap().unwrap();
    assert_eq!(selected.variable, VARIABLE);
    assert_eq!(selected.roots.source(), Path::new(&good));
    assert_eq!(selected.roots.len(), 1);
}

#[test]
fn ssl_cert_file_is_read_when_the_trogonai_variable_is_unset() {
    let scratch = Scratch::new("fallback");
    let good = scratch.file("good.pem", ca_pem().as_bytes());
    let environment = MapEnvironment::new().with(FALLBACK_VARIABLE, good);
    let selected = resolve(&environment).unwrap().unwrap();
    assert_eq!(selected.variable, FALLBACK_VARIABLE);
}

#[test]
fn an_empty_trogonai_variable_disables_ssl_cert_file() {
    let environment = MapEnvironment::new()
        .with(VARIABLE, "")
        .with(FALLBACK_VARIABLE, "/nonexistent/should-not-be-read.pem");
    assert!(resolve(&environment).unwrap().is_none());
}

#[test]
fn an_unreadable_file_fails_selection_naming_variable_and_path() {
    let path = "/nonexistent/trogonai-extra-ca/ca.pem";
    let environment = MapEnvironment::new().with(FALLBACK_VARIABLE, path);
    let message = resolve(&environment).unwrap_err();
    assert!(message.starts_with("SSL_CERT_FILE: "), "{message}");
    assert!(message.contains(path), "{message}");
}

#[test]
fn a_file_without_certificates_fails_selection_naming_the_file() {
    let scratch = Scratch::new("empty");
    let junk = scratch.file("junk.pem", b"not a certificate\n");
    let environment = MapEnvironment::new().with(VARIABLE, junk.clone());
    let message = resolve(&environment).unwrap_err();
    assert!(message.starts_with("TROGONAI_AGENT_EXTRA_CA_FILE: "), "{message}");
    assert!(message.contains(&junk), "{message}");
    assert!(message.contains("no PEM certificates"), "{message}");
}
