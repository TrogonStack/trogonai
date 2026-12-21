use super::*;

#[test]
fn a_media_type_the_server_stated_is_not_the_same_as_one_trogonai_guessed() {
    let stated = Classification::declared(Kind::Html, "text/html");
    let guessed = Classification::inferred(Kind::Html, "text/html");

    assert_eq!(stated.kind(), guessed.kind());
    assert_eq!(stated.mime_type(), guessed.mime_type());
    assert!(stated.is_declared());
    assert!(!guessed.is_declared());
    assert_ne!(stated, guessed);
}

#[test]
fn a_body_nobody_classified_is_bytes_trogonai_will_not_convert() {
    let unknown = Classification::default();

    assert_eq!(unknown.kind(), Kind::Binary);
    assert_eq!(unknown.mime_type(), "");
    assert!(!unknown.is_declared());
}
