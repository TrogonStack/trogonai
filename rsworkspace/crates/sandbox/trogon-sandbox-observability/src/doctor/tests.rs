use std::time::Duration;

use super::*;

#[test]
fn warnings_include_a_fix_without_failing_the_report() -> Result<(), serde_json::Error> {
    let mut report = CheckReport::default();
    report.require("agent", true, "install the agent");
    report.record("limits", CheckStatus::Warn { fix: "delegate CPU" });
    assert!(report.passed());
    assert_eq!(report.render(false)?, "PASS  agent\nWARN  limits\n      delegate CPU");
    let json: serde_json::Value = serde_json::from_str(&report.render(true)?)?;
    assert_eq!(
        json["checks"][0],
        serde_json::json!({"name": "agent", "status": "pass"})
    );
    assert_eq!(json["checks"][1]["fix"], "delegate CPU");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_stalled_probe_fails_after_ten_seconds() -> Result<(), serde_json::Error> {
    let mut report = CheckReport::default();
    let start = tokio::time::Instant::now();
    report.probe("agent", "check the agent", std::future::pending()).await;
    assert_eq!(start.elapsed(), Duration::from_secs(10));
    assert!(!report.passed());
    assert_eq!(report.render(false)?, "FAIL  agent\n      check the agent");
    Ok(())
}

#[tokio::test]
async fn failure_carries_the_fix_and_changes_the_exit_decision() -> Result<(), serde_json::Error> {
    let mut report = CheckReport::default();
    report.probe("broker", "start the broker", async { false }).await;
    assert!(!report.passed());
    assert!(report.render(false)?.contains("start the broker"));
    let json: serde_json::Value = serde_json::from_str(&report.render(true)?)?;
    assert_eq!(json["checks"][0]["status"], "fail");
    Ok(())
}
