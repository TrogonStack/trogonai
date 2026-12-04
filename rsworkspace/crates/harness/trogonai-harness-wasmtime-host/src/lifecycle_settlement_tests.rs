//! Unit tests.

use super::*;

#[derive(Debug)]
enum GuestError {
    Cancelled,
}

#[test]
fn a_clean_run_reports_only_how_shutdown_went() {
    assert!(settle_lifecycle(Ok(()), Ok(())).is_ok());
    let error =
        settle_lifecycle(Ok(()), Err(anyhow::anyhow!("shutdown broke"))).expect_err("shutdown failure surfaces");
    assert_eq!(error.to_string(), "shutdown broke");
}

#[test]
fn a_failed_run_is_the_primary_error_even_when_shutdown_also_fails() {
    let error = settle_lifecycle(Err(anyhow::anyhow!("run broke")), Ok(())).expect_err("run failure surfaces");
    assert_eq!(error.to_string(), "run broke");

    let error = settle_lifecycle(
        Err(anyhow::anyhow!("run broke")),
        Err(anyhow::anyhow!("shutdown broke")),
    )
    .expect_err("both failures surface");
    assert_eq!(error.to_string(), "run broke");
    assert_eq!(format!("{error:#}"), "run broke: shutdown broke");
}

#[test]
fn every_layer_of_a_lifecycle_step_is_named_after_the_step() {
    assert!(lifecycle_step::<GuestError>(Ok(Ok(Ok(()))), "core run").is_ok());
    let guest = lifecycle_step(Ok(Ok(Err(GuestError::Cancelled))), "core run").expect_err("guest error");
    assert_eq!(guest.to_string(), "core run failed: Cancelled");
    let trap = lifecycle_step::<GuestError>(Ok(Err(wasmtime::Error::msg("trap"))), "core run").expect_err("trap");
    assert_eq!(format!("{trap:#}"), "core run failed: trap");
    let store =
        lifecycle_step::<GuestError>(Err(wasmtime::Error::msg("store gone")), "core run").expect_err("store failure");
    assert_eq!(format!("{store:#}"), "core run failed: store gone");
}
