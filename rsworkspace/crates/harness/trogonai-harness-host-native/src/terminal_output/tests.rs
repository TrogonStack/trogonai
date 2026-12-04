use super::*;

#[test]
fn formatted_stdout_uses_the_same_seam_as_plain_text() {
    write_stdout_fmt(format_args!("")).expect("writing an empty formatted line succeeds");
}

#[test]
fn writing_nothing_at_whatever_this_process_inherited_as_stdout_succeeds() {
    // Writing escape sequences at the terminal running the suite would
    // scribble on it, so this pins only that the seam reaches the write
    // and reports back.
    NativeTerminalOutput::new()
        .write_all(b"")
        .expect("writing no bytes at standard output succeeds");
}
