use super::SecretBytes;

#[test]
fn a_secret_reports_its_size_and_none_of_its_bytes() {
    let secret = SecretBytes::from_text("device-code");
    assert_eq!(format!("{secret:?}"), "SecretBytes(11 bytes redacted)");
}

#[test]
fn text_that_is_not_text_reads_as_nothing_rather_than_panicking() {
    let secret = SecretBytes::new(vec![0xff, 0xfe]);
    assert_eq!(secret.expose_text(), "");
    assert_eq!(secret.expose(), &[0xff, 0xfe]);
}

#[test]
fn a_secret_can_be_assembled_a_piece_at_a_time() {
    let mut secret = SecretBytes::empty();
    assert!(secret.is_empty());
    secret.push_text("token=");
    secret.push(b'a');
    assert_eq!(secret.expose_text(), "token=a");
    assert_eq!(secret.len(), 7);
}
