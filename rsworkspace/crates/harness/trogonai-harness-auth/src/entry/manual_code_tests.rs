use super::*;

#[test]
fn control_bytes_and_bytes_past_the_ceiling_are_ignored() {
    let mut entry = ManualCodeEntry::new();
    assert_eq!(entry.push(b'\n'), Keystroke::Ignored);
    assert_eq!(entry.push(b'a'), Keystroke::Accepted);
    assert!(entry.replace(&"a".repeat(MAX_MANUAL_CODE_BYTES)));
    assert_eq!(entry.push(b'b'), Keystroke::Ignored);
}

#[test]
fn replace_trims_ascii_whitespace_and_refuses_non_printable_input() {
    let mut entry = ManualCodeEntry::new();
    assert!(entry.replace("  draft-code  "));
    assert_eq!(entry.mask_count(), "draft-code".len());
    assert!(!entry.replace("\n"));
    assert!(!entry.replace("bad\0code"));
}
