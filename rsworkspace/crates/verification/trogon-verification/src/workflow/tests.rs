use super::{Decision, Progress, Result};

#[test]
fn source_proof_resume_identifies_only_the_current_request() -> Result<()> {
    let request = Decision {
        id: "wf-request".into(),
        position: 8,
        ..Default::default()
    };
    let reference = "c".repeat(64);
    let view = serde_json::to_value(Progress::source_proof(8, &request, &reference)?)?;
    assert_eq!(view["stage"], "source-proof");
    assert_eq!(view["position"], 8);
    assert_eq!(view["request_ref"], reference);
    assert!(Progress::source_proof(9, &request, &reference).is_err());
    Ok(())
}
