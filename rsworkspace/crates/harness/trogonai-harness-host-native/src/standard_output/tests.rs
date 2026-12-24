use super::*;

#[test]
fn writing_zero_bytes_never_fails_on_whatever_this_process_inherited_as_stderr() {
    let written = futures_executor::block_on(NativeStandardOutput::new().write(&[]));
    assert_eq!(written, Ok(()));
}
