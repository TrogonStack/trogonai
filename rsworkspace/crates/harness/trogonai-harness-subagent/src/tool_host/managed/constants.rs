/// How long one pulse of a terminal wait may sleep.
pub const TERMINAL_WAIT_PULSE_MS: u64 = 100;

/// The most steering continuations one runtime may retain.
pub(super) const MAX_YIELDED_CHILDREN: usize = 64;
