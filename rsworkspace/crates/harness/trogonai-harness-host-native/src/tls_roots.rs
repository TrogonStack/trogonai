//! Extra certificate authorities trusted in addition to the bundled public roots.
//!
//! A network that inspects TLS (a corporate proxy, some sandboxes) re-signs every
//! HTTPS response with its own CA. The native transport trusts only the bundled
//! Mozilla roots, so without a way to name that CA every provider request fails
//! during the handshake.
//!
//! [`ExtraTlsRoots`] reads a PEM file naming such CAs and builds a client TLS
//! configuration that trusts the bundled roots *plus* those CAs. Trust is only
//! ever added: a named file can never remove public trust, and nothing here
//! disables certificate or hostname verification. A file that cannot be read,
//! holds no certificate, or holds one that is not a CA certificate is an error
//! that names the file, never a silent fall back to fewer roots.
//!
//! A binary installs one set for the whole process with
//! [`install_process_extra_roots`] before it builds any transport or pool;
//! [`crate::http::NativeHttpTransport`] and [`crate::http_pool::HttpPool`] then
//! pick it up wherever they would otherwise use only the bundled roots.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::{self, PemObject};

mod constants;
pub use constants::{MAX_EXTRA_TLS_ROOT_BYTES, MAX_EXTRA_TLS_ROOT_FILE_BYTES, MAX_EXTRA_TLS_ROOTS};

/// Why a file of extra roots was refused. Every variant names the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtraTlsRootsError {
    /// The file could not be opened or read.
    #[error("extra CA file {}: cannot be read: {kind}", path.display())]
    Unreadable {
        /// The file.
        path: PathBuf,
        /// What the operating system reported.
        kind: io::ErrorKind,
    },
    /// The file is not well-formed PEM.
    #[error("extra CA file {}: is not valid PEM", path.display())]
    MalformedPem {
        /// The file.
        path: PathBuf,
    },
    /// The file is PEM but contains no `CERTIFICATE` block.
    #[error("extra CA file {}: no PEM certificates found", path.display())]
    NoCertificates {
        /// The file.
        path: PathBuf,
    },
    /// A certificate cannot be parsed as X.509.
    #[error(
        "extra CA file {}: certificate {} is not a valid X.509 certificate",
        path.display(),
        index + 1
    )]
    InvalidCertificate {
        /// The file.
        path: PathBuf,
        /// Zero-based position of the certificate in the file.
        index: usize,
    },
    /// A certificate parses but is not marked as a certificate authority
    /// (`basicConstraints` with `CA:TRUE`), such as a server's own certificate.
    #[error(
        "extra CA file {}: certificate {} is not a CA certificate (basicConstraints CA:TRUE is missing)",
        path.display(),
        index + 1
    )]
    NotACertificateAuthority {
        /// The file.
        path: PathBuf,
        /// Zero-based position of the certificate in the file.
        index: usize,
    },
    /// The file names more than [`MAX_EXTRA_TLS_ROOTS`] certificates.
    #[error(
        "extra CA file {}: more than {MAX_EXTRA_TLS_ROOTS} certificates",
        path.display()
    )]
    TooManyCertificates {
        /// The file.
        path: PathBuf,
    },
    /// The file or one of its certificates exceeds the size limit.
    #[error("extra CA file {}: exceeds the size limit", path.display())]
    TooLarge {
        /// The file.
        path: PathBuf,
    },
}

/// Validated extra roots, and the client TLS configuration that trusts them
/// alongside the bundled public roots.
#[derive(Clone)]
pub struct ExtraTlsRoots {
    source: PathBuf,
    count: usize,
    tls_config: ureq::tls::TlsConfig,
}

impl std::fmt::Debug for ExtraTlsRoots {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExtraTlsRoots")
            .field("source", &self.source)
            .field("certificates", &self.count)
            .finish_non_exhaustive()
    }
}

impl ExtraTlsRoots {
    /// Reads and validates the PEM file at `path`.
    ///
    /// # Errors
    ///
    /// Returns an [`ExtraTlsRootsError`] naming `path` when the file cannot be
    /// read or does not hold only valid CA certificates.
    pub fn from_file(path: &Path) -> Result<Self, ExtraTlsRootsError> {
        let unreadable = |error: io::Error| ExtraTlsRootsError::Unreadable {
            path: path.to_path_buf(),
            kind: error.kind(),
        };
        let metadata = std::fs::metadata(path).map_err(unreadable)?;
        // Checked before reading so a path naming something huge (or a device)
        // is refused without pulling it into memory.
        if metadata.len() > MAX_EXTRA_TLS_ROOT_FILE_BYTES {
            return Err(ExtraTlsRootsError::TooLarge {
                path: path.to_path_buf(),
            });
        }
        let pem = std::fs::read(path).map_err(unreadable)?;
        Self::from_pem(path, &pem)
    }

    /// Validates PEM text read from `source`.
    ///
    /// `source` is only used to name the file in errors and diagnostics.
    ///
    /// # Errors
    ///
    /// Returns an [`ExtraTlsRootsError`] naming `source` when `pem` does not
    /// hold only valid CA certificates.
    pub fn from_pem(source: &Path, pem: &[u8]) -> Result<Self, ExtraTlsRootsError> {
        let path = || source.to_path_buf();
        if u64::try_from(pem.len()).unwrap_or(u64::MAX) > MAX_EXTRA_TLS_ROOT_FILE_BYTES {
            return Err(ExtraTlsRootsError::TooLarge { path: path() });
        }
        let mut extras: Vec<CertificateDer<'static>> = Vec::new();
        for item in CertificateDer::pem_slice_iter(pem) {
            let certificate = item.map_err(|error| match error {
                pem::Error::NoItemsFound => ExtraTlsRootsError::NoCertificates { path: path() },
                _ => ExtraTlsRootsError::MalformedPem { path: path() },
            })?;
            if extras.len() == MAX_EXTRA_TLS_ROOTS {
                return Err(ExtraTlsRootsError::TooManyCertificates { path: path() });
            }
            if certificate.len() > MAX_EXTRA_TLS_ROOT_BYTES {
                return Err(ExtraTlsRootsError::TooLarge { path: path() });
            }
            extras.push(certificate);
        }
        if extras.is_empty() {
            return Err(ExtraTlsRootsError::NoCertificates { path: path() });
        }
        // ureq builds its root store with `add_parsable_certificates`, which
        // skips what it cannot parse. Validating here first is what turns a bad
        // certificate into an error instead of quietly trusting fewer roots.
        //
        // A rustls root store also accepts any parseable certificate as an
        // anchor, a server's own leaf included. Only a certificate marked as a
        // CA is admitted, so the file names authorities rather than pinning
        // individual servers.
        let mut validated = rustls::RootCertStore::empty();
        for (index, certificate) in extras.iter().enumerate() {
            let is_ca = match x509_parser::parse_x509_certificate(certificate.as_ref()) {
                Ok((_, parsed)) => parsed.is_ca(),
                Err(_) => {
                    return Err(ExtraTlsRootsError::InvalidCertificate { path: path(), index });
                }
            };
            if !is_ca {
                return Err(ExtraTlsRootsError::NotACertificateAuthority { path: path(), index });
            }
            validated
                .add(certificate.clone())
                .map_err(|_| ExtraTlsRootsError::InvalidCertificate { path: path(), index })?;
        }
        let count = extras.len();
        let roots: Vec<ureq::tls::Certificate<'static>> = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .chain(extras.iter())
            .map(|certificate| ureq::tls::Certificate::from_der(certificate.as_ref()).to_owned())
            .collect();
        let tls_config = client_tls_config(roots.into());
        Ok(Self {
            source: source.to_path_buf(),
            count,
            tls_config,
        })
    }

    /// The file the roots were read from.
    #[must_use]
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// How many extra certificates the file named.
    #[must_use]
    pub fn len(&self) -> usize {
        self.count
    }

    /// Always false: an empty file is refused at construction.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// How many roots the built configuration trusts in total: the bundled
    /// public roots plus [`Self::len`].
    #[must_use]
    pub fn trusted_root_count(&self) -> usize {
        match self.tls_config.root_certs() {
            ureq::tls::RootCerts::Specific(roots) => roots.len(),
            _ => 0,
        }
    }

    /// How many public roots are bundled into the binary.
    #[must_use]
    pub fn bundled_root_count() -> usize {
        webpki_root_certs::TLS_SERVER_ROOT_CERTS.len()
    }

    /// The client TLS configuration that trusts the bundled public roots plus
    /// these. It changes only which roots are trusted; certificate and hostname
    /// verification stay on.
    ///
    /// Exposed so a transport this crate does not build (the isolated-command
    /// egress proxy) can add the same roots without re-reading the file.
    #[must_use]
    pub fn tls_config(&self) -> &ureq::tls::TlsConfig {
        &self.tls_config
    }
}

static PROCESS_EXTRA_ROOTS: OnceLock<ExtraTlsRoots> = OnceLock::new();

/// Makes `roots` the extra trust of every native transport and pool this
/// process builds from now on.
///
/// Call it once, at startup, before building any
/// [`crate::http_pool::HttpPool`]: a pool builds its client when it is created,
/// so one created earlier keeps only the bundled roots.
///
/// # Errors
///
/// Returns `roots` back when a set is already installed; the first one stays.
pub fn install_process_extra_roots(roots: ExtraTlsRoots) -> Result<(), ExtraTlsRoots> {
    PROCESS_EXTRA_ROOTS.set(roots)
}

/// The extra roots installed for this process, if any.
#[must_use]
pub fn process_extra_roots() -> Option<&'static ExtraTlsRoots> {
    PROCESS_EXTRA_ROOTS.get()
}

/// The TLS configuration of a client that trusts exactly `roots`.
///
/// It always names its crypto provider: left unset, `ureq` takes the process
/// default, or `ring`, which has no post-quantum key exchange.
pub(crate) fn client_tls_config(roots: ureq::tls::RootCerts) -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(roots)
        .unversioned_rustls_crypto_provider(Arc::new(trogon_std::post_quantum_preferred_provider()))
        .build()
}

/// The configuration of a client given no roots of its own: the bundled public
/// roots, plus the process's extra ones.
pub(crate) fn process_tls_config() -> ureq::tls::TlsConfig {
    process_extra_roots().map_or_else(
        || client_tls_config(ureq::tls::RootCerts::WebPki),
        |roots| roots.tls_config().clone(),
    )
}
