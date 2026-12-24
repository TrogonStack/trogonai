#![allow(unused_imports)]

pub mod live_harness;

pub use live_harness::{
    watchdog_main, HarnessOptions, LiveEngine, LiveHarness, LiveRunRecord, Profile,
};

#[test]
#[ignore = "internal watchdog entry point"]
fn live_watchdog_entry() {
    if std::env::var_os(live_harness::WATCHDOG_RECORD_ENV).is_none() {
        return;
    }
    std::process::exit(live_harness::watchdog_entry());
}
