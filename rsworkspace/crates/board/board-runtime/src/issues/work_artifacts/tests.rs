use super::*;

#[test]
fn deployed_output_receipt_preserves_the_retry_result() -> Result<()> {
    let receipt: CompletedOutputs = serde_json::from_slice(include_bytes!("fixtures/task.outputs_attached.json"))?;
    assert_eq!(receipt.issue, "thr-01jd0000000000000000000050");
    assert_eq!(receipt.principal, Principal::Person("owner".to_owned().try_into()?));
    assert_eq!(receipt.digest, [17; 32]);
    assert_eq!(receipt.numbers, [2, 5]);
    Ok(())
}
