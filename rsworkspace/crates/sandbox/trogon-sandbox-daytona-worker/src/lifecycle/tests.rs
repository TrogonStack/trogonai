use serde_json::json;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn no_idle_limit_overrides_project_defaults() -> TestResult {
    let policy = LifecyclePolicy::new(600, None, None)?;
    assert_eq!(
        serde_json::to_value(policy)?,
        json!({
            "timeout_seconds": 600,
            "on_timeout": "stop",
            "idle_expiry_seconds": -1,
            "wake_on_request": false
        })
    );
    Ok(())
}

#[test]
fn the_idle_limit_keeps_seconds_above_daytonas_minimum() -> TestResult {
    for (seconds, expected) in [(1, 60), (60, 60), (61, 61)] {
        let policy = LifecyclePolicy::new(600, Some(seconds), None)?;
        let json = serde_json::to_value(policy)?;
        assert_eq!(json["idle_expiry_seconds"], expected);
        assert_eq!(json["on_idle_timeout"], "stop");
    }
    Ok(())
}

#[test]
fn an_explicit_native_interval_overrides_the_idle_limit_in_minutes() -> TestResult {
    let policy = LifecyclePolicy::new(600, Some(90), Some(7))?;
    assert_eq!(serde_json::to_value(policy)?["idle_expiry_seconds"], 420);
    let disabled = serde_json::to_value(LifecyclePolicy::new(600, Some(90), Some(0))?)?;
    assert_eq!(disabled["idle_expiry_seconds"], -1);
    assert!(disabled.get("on_idle_timeout").is_none());
    Ok(())
}

#[test]
fn invalid_timeouts_are_refused() {
    assert!(LifecyclePolicy::new(0, None, None).is_err());
    assert!(LifecyclePolicy::new(u32::MAX, None, None).is_err());
    assert!(LifecyclePolicy::new(60, Some(u32::MAX), None).is_err());
}
