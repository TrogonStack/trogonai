/// The only import a model-call plugin may declare.
pub(super) const TYPES_IMPORT: &str = "trogonstack:trogonai-model-call/types@0.1.0";

/// The largest component file the loader reads.
pub(super) const COMPONENT_BYTES: usize = 8 * 1024 * 1024;

/// Memory one instance may hold.
pub(super) const MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// Instructions one invocation may run, instantiation included.
pub(super) const FUEL: u64 = 50_000_000;

/// Host memory one invocation may spend lifting values out of the guest.
pub(super) const HOSTCALL_FUEL: usize = 1024 * 1024;
