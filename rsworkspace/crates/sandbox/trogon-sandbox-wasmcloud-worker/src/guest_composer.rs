use crate::{CappedGuest, ComposeError, ComposedComponent, Composer};

/// Turns a capped guest into the component the host runs.
pub trait GuestComposer: Send + Sync {
    fn compose(&self, guest: &CappedGuest) -> Result<ComposedComponent, ComposeError>;
}

impl GuestComposer for Composer {
    fn compose(&self, guest: &CappedGuest) -> Result<ComposedComponent, ComposeError> {
        Composer::compose(self, guest)
    }
}
