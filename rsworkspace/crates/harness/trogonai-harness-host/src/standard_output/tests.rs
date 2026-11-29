use super::*;

#[test]
fn a_host_with_no_standard_error_says_so_rather_than_failing_obscurely() {
    let written = futures_executor::block_on(NoStandardOutput.write(b"native pty control frame"));
    assert_eq!(written.err(), Some(StandardOutputError::Unsupported));
}
