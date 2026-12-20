use trogon_sandbox_contract::{GuestRuntime, SandboxSpec};

use crate::guest_unsupported_error::GuestUnsupportedError;

/// Rejects a spec that names a guest platform other than `advertised`, the one the worker advertises as
/// `placement.guest`. A worker that advertises none cannot vouch for any, so it refuses every named guest.
///
/// The broker places such a lease only on a matching worker, but a worker can restart with another guest between
/// selection and dispatch. Takes the guest instead of the whole profile, because some workers learn theirs at startup
/// and keep it apart from a static profile.
pub fn reject_unsupported_guest(
    spec: &SandboxSpec,
    advertised: Option<GuestRuntime>,
) -> Result<(), GuestUnsupportedError> {
    match spec.platform().guest {
        Some(requested) if !advertised.is_some_and(|runtime| requested.matches(runtime)) => {
            Err(GuestUnsupportedError::new(requested, advertised))
        }
        _ => Ok(()),
    }
}
