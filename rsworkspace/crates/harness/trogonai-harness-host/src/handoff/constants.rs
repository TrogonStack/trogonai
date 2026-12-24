/// Maximum successor claims allowed for one unresolved turn.
pub const MAX_RECOVERY_CLAIMS: usize = 64;

/// Maximum terminal repair claims before a session remains durably halted.
pub const MAX_TERMINAL_REPAIRS: usize = 2;

/// Maximum immutable worker-admission identities retained per journal.
pub const MAX_WORKER_ADMISSIONS: usize = 64;

/// Maximum immutable host metadata bytes bound to one worker admission.
pub const MAX_WORKER_ADMISSION_BYTES: usize = 8 * 1024;

/// Maximum claim receipts one journal's authority retains.
pub const MAX_RECEIPTS: usize = 4096;
