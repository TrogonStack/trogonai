//! Constants for the `ask::run::headless_interrupt` module.

use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The process-wide flags a caught SIGINT/SIGTERM sets. `Scope::install` clones these into its own fields rather than allocating fresh ones, so a caller with no `Scope` in hand can still observe them through [`cancel_requested`].
pub(super) static SIGINT_FLAG: LazyLock<Arc<AtomicBool>> = LazyLock::new(|| Arc::new(AtomicBool::new(false)));

pub(super) static SIGTERM_FLAG: LazyLock<Arc<AtomicBool>> = LazyLock::new(|| Arc::new(AtomicBool::new(false)));

/// Exit code for a run stopped by SIGINT.
pub(crate) const EXIT_CODE_INTERRUPT: u8 = 130;

/// Exit code for a run stopped by SIGTERM.
pub(crate) const EXIT_CODE_TERMINATION: u8 = 143;

/// One coordinator may be installed at a time.
pub(super) static COORDINATOR_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) const FORWARD_POLL_INTERVAL: Duration = Duration::from_millis(10);
