//! `TROGONAI_AGENT_EXTRA_CA_FILE` / `SSL_CERT_FILE`: extra certificate
//! authorities every native HTTPS request trusts.
//!
//! A network that inspects TLS re-signs HTTPS with its own CA, which the
//! bundled public roots do not include, so every provider request fails during
//! the handshake. Naming that CA's PEM file here makes the native transport
//! trust it *in addition to* the bundled roots; it never replaces them, so a
//! stray file cannot remove public trust, and verification is never turned off.
//!
//! `TROGONAI_AGENT_EXTRA_CA_FILE` is read first. When it is unset,
//! `SSL_CERT_FILE` is read instead, because sandboxes and proxies that
//! intercept TLS commonly set it for curl, git and Python already. Setting
//! `TROGONAI_AGENT_EXTRA_CA_FILE` to an empty value ignores both.
//!
//! The file is read once, beside the entry's other selections and before any
//! transport or pool is built. A file that cannot be read or does not hold only
//! valid CA certificates fails the launch with a message naming the variable
//! and the file, instead of quietly running with fewer roots than asked for.

mod constants;

use std::path::Path;

use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::tls_roots::{ExtraTlsRoots, install_process_extra_roots};

use crate::doctor::ExtraTlsRootsReport;
use constants::SELECTED;
pub(crate) use constants::{FALLBACK_VARIABLE, VARIABLE};

/// Extra roots one variable named.
#[derive(Debug, Clone)]
pub(crate) struct Selected {
    /// Which variable named the file.
    pub(crate) variable: &'static str,
    /// The validated roots.
    pub(crate) roots: ExtraTlsRoots,
}

/// Reads the roots `environment` names, without installing them.
///
/// # Errors
///
/// Returns the message to print when a variable names a file that cannot be
/// used.
pub(crate) fn resolve(environment: &dyn Environment) -> Result<Option<Selected>, String> {
    let (variable, value) = match environment.var(VARIABLE) {
        Some(value) => (VARIABLE, value),
        None => match environment.var(FALLBACK_VARIABLE) {
            Some(value) => (FALLBACK_VARIABLE, value),
            None => return Ok(None),
        },
    };
    let path = value.trim();
    if path.is_empty() {
        return Ok(None);
    }
    let roots = ExtraTlsRoots::from_file(Path::new(path)).map_err(|error| format!("{variable}: {error}"))?;
    Ok(Some(Selected { variable, roots }))
}

/// Reads the roots `environment` names and installs them for the process.
///
/// # Errors
///
/// Returns the message to print when a variable names a file that cannot be
/// used.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let selected = resolve(environment)?;
    if let Some(selected) = &selected {
        // A second install can only come from a second entry in one process,
        // which reads the same environment; the first set stays.
        let _ = install_process_extra_roots(selected.roots.clone());
    }
    let _ = SELECTED.set(selected);
    Ok(())
}

/// What `trogonai-agent doctor` reports about extra roots.
pub fn report() -> Option<ExtraTlsRootsReport<'static>> {
    SELECTED
        .get()
        .and_then(Option::as_ref)
        .map(|selected| ExtraTlsRootsReport {
            variable: selected.variable,
            path: selected.roots.source(),
            certificates: selected.roots.len(),
        })
}

#[cfg(test)]
mod tests;
