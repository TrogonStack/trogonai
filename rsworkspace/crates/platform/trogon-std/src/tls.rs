//! Process-wide TLS provider selection for rustls.
//!
//! rustls only derives its process-level [`rustls::crypto::CryptoProvider`] from
//! crate features when exactly one provider feature is enabled. A dependency
//! graph that reaches both `aws-lc-rs` and `ring` leaves the choice ambiguous,
//! and rustls panics on the first handshake rather than guessing. Installing the
//! provider explicitly removes the dependency on feature unification, so adding
//! a dependency cannot change which cryptography a binary uses.
//!
//! Call [`install_default_crypto_provider`] before the first TLS handshake,
//! ahead of any client construction or task spawn. Libraries that open TLS
//! connections on a binary's behalf call it too, so every caller shares one
//! provider no matter which of them runs first.

use rustls::crypto::aws_lc_rs::kx_group::{SECP256R1, SECP384R1, X25519, X25519MLKEM768};

/// Installs [`post_quantum_preferred_provider`] as the process-wide rustls
/// [`rustls::crypto::CryptoProvider`].
///
/// Calling it again once a provider is installed does nothing, so a binary and
/// the libraries it links can each make sure a provider exists without
/// coordinating which of them goes first.
pub fn install_default_crypto_provider() {
    let _ = post_quantum_preferred_provider().install_default();
}

/// Returns the aws-lc-rs provider with hybrid post-quantum key exchange first.
///
/// The explicit order keeps negotiation independent of Cargo feature
/// unification, which may otherwise change the provider's default preference.
pub fn post_quantum_preferred_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::CryptoProvider {
        kx_groups: vec![X25519MLKEM768, X25519, SECP256R1, SECP384R1],
        ..rustls::crypto::aws_lc_rs::default_provider()
    }
}

#[cfg(any(test, feature = "tls-test-support"))]
pub mod test_support;

#[cfg(test)]
mod tests;
