use super::*;

#[test]
fn a_host_with_no_standard_input_says_so_rather_than_failing_obscurely() {
    let mut buffer = [0u8; 8];
    let read = futures_executor::block_on(NoStandardInput.read(&mut buffer));
    assert_eq!(read.err(), Some(StandardInputError::Unsupported));
}
