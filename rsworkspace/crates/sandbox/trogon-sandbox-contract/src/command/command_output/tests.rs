use super::CommandOutput;

#[test]
fn preserves_native_status_and_reports_known_signals() {
    assert_eq!(CommandOutput::from_exit(Some(125), None), Some(125));
    assert_eq!(CommandOutput::from_exit(None, Some(9)), Some(137));
    assert_eq!(CommandOutput::from_exit(Some(0), Some(9)), Some(137));
    assert_eq!(CommandOutput::from_exit(Some(7), Some(0)), Some(7));
    assert_eq!(CommandOutput::from_exit(None, None), None);
}
