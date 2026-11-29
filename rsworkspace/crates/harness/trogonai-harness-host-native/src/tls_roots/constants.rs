/// How many certificates one file may name.
///
/// Sized for a whole system bundle (a distribution's `ca-certificates.crt`
/// holds a few hundred), which is what `SSL_CERT_FILE` usually points at.
pub const MAX_EXTRA_TLS_ROOTS: usize = 1024;

/// How large one certificate may be.
pub const MAX_EXTRA_TLS_ROOT_BYTES: usize = 64 * 1024;

/// How large the whole file may be.
pub const MAX_EXTRA_TLS_ROOT_FILE_BYTES: u64 = 16 * 1024 * 1024;
