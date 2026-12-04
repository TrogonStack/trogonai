//! Process-local proof that a request-path credential load succeeded recently.
//!
//! The stamp is a pair of `u32`/`u8` atomics so 32-bit wasm can load it. Zero
//! milliseconds means "never verified". Wrapping subtraction keeps window
//! comparisons correct across the ~49 day wrap. Admission and forced refreshes
//! must not consult [`request_path_credential_verified_recently`].

use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_types::{CredentialSource, UnixMillis};

use crate::failure::CredentialRefreshMode;

mod constants;
use constants::{REQUEST_PATH_VERIFIED_WINDOW_MS, SOURCE_NONE};

static REQUEST_PATH_VERIFIED_MS: AtomicU32 = AtomicU32::new(0);
static REQUEST_PATH_VERIFIED_SOURCE: AtomicU8 = AtomicU8::new(SOURCE_NONE);

const fn stamp_ms(now: UnixMillis) -> u32 {
    now.as_millis() as u32
}

const fn source_stamp_id(source: CredentialSource) -> u8 {
    match source {
        CredentialSource::VercelOidcToken => 0,
        CredentialSource::AiGatewayApiKey => 1,
        CredentialSource::TrogonaiLogin => 2,
        CredentialSource::StoredKey => 3,
        CredentialSource::ChatgptSubscription => 4,
        CredentialSource::GrokSubscription => 5,
        CredentialSource::HostManaged => 6,
        CredentialSource::Configured => 7,
    }
}

/// Records that `source`'s credential was loaded successfully.
pub(crate) fn note_request_path_credential_verified(source: CredentialSource, now: UnixMillis) {
    REQUEST_PATH_VERIFIED_SOURCE.store(source_stamp_id(source), Ordering::SeqCst);
    REQUEST_PATH_VERIFIED_MS.store(stamp_ms(now), Ordering::SeqCst);
}

/// True when one refreshable source's credential was loaded successfully within
/// the skip window.
#[must_use]
pub fn request_path_credential_verified_recently(source: CredentialSource, now: UnixMillis) -> bool {
    let verified_ms = REQUEST_PATH_VERIFIED_MS.load(Ordering::SeqCst);
    if verified_ms == 0 {
        return false;
    }
    if REQUEST_PATH_VERIFIED_SOURCE.load(Ordering::SeqCst) != source_stamp_id(source) {
        return false;
    }
    stamp_ms(now).wrapping_sub(verified_ms) < REQUEST_PATH_VERIFIED_WINDOW_MS
}

#[cfg(test)]
fn reset_request_path_credential_verification() {
    REQUEST_PATH_VERIFIED_MS.store(0, Ordering::SeqCst);
    REQUEST_PATH_VERIFIED_SOURCE.store(SOURCE_NONE, Ordering::SeqCst);
}

/// Whether a request-path `.if_needed` reload should skip the secret store.
#[must_use]
pub fn skip_redundant_request_path_reload(
    mode: CredentialRefreshMode,
    source: CredentialSource,
    now: UnixMillis,
    tracer: &Tracer,
) -> bool {
    if mode != CredentialRefreshMode::IfNeeded {
        return false;
    }
    if !request_path_credential_verified_recently(source, now) {
        return false;
    }
    trace_log!(
        tracer,
        "auth",
        "credential refresh skipped source={source} reason=verified_recently"
    );
    true
}

#[cfg(test)]
mod tests;
