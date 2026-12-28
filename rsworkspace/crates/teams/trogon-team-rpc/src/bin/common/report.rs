use anyhow::Result;
use serde_json::Value;
use std::io::Write;

pub(super) fn report(result: Result<Value>, drain: Result<()>, mut output: impl Write) -> Result<()> {
    // The server may already have committed a claim or a post. A local
    // cleanup failure must never invite a retry or hide the attempted ID.
    if drain.is_err() {
        let _ = writeln!(std::io::stderr().lock(), "warning: Team broker cleanup failed");
    }
    writeln!(output, "{}", result?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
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
}
