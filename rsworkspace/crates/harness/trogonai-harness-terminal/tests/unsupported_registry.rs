//! Unsupported hosts cannot produce work to poll or complete.

use std::convert::Infallible;

use trogonai_harness_terminal::TerminalBackend;
use trogonai_harness_terminal::native_session::UnsupportedRegistry;

#[test]
fn unsupported_registry_cannot_have_pending_or_polled_work() {
    fn require_uninhabited_work<B: TerminalBackend<Pending = Infallible, Polled = Infallible>>() {}

    require_uninhabited_work::<UnsupportedRegistry>();
}
