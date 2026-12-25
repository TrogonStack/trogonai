/// The most runtime bindings one lease takes.
pub(super) const MAX_RUNTIME_BINDINGS: usize = 256;

/// Registry names of runtime bindings start with this, so they cannot overwrite a binding the lease's spec declared.
pub(super) const NAME_PREFIX: &str = "vault.";
