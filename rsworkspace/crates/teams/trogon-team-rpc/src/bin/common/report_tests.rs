use super::*;
use trogon_team_rpc::ClaimNextError;

#[test]
fn drain_failure_preserves_committed_claim() -> Result<()> {
    let mut output = Vec::new();
    let claim = serde_json::json!({"task_id": "review", "fencing_token": 2});
    report(Ok(claim.clone()), Err(anyhow::anyhow!("offline")), &mut output)?;
    assert_eq!(serde_json::from_slice::<Value>(&output)?, claim);
    Ok(())
}

#[test]
fn drain_failure_preserves_uncertain_task_identity() {
    let mut output = Vec::new();
    let failure = ClaimNextError::ClaimAmbiguous {
        task_id: "review".into(),
    };
    let result = report(
        Err(failure.clone().into()),
        Err(anyhow::anyhow!("offline")),
        &mut output,
    );
    assert_eq!(result.err().and_then(|e| e.downcast().ok()), Some(failure));
    assert!(output.is_empty());
}
