use super::*;

#[test]
fn a_value_that_fits_is_handed_back_whole() {
    let bounded = bounded_encoded_scalar("plain text", 64);
    assert_eq!(bounded.text, "plain text");
    assert_eq!(bounded.observed_bytes, 10);
    assert!(!bounded.was_cut());
}

#[test]
fn the_bound_is_on_the_encoded_length_not_the_original() {
    let value = "<script>";
    let encoded = ModelScalar::encode(value).into_string();
    assert!(encoded.len() > value.len(), "encoding lengthens this value");
    let bounded = bounded_encoded_scalar(value, value.len());
    assert_eq!(bounded.observed_bytes, encoded.len());
    assert!(bounded.text.len() <= value.len());
}

#[test]
fn a_cut_never_leaves_half_an_entity_behind() {
    let encoded = ModelScalar::encode("a<b").into_string();
    let entity_start = encoded.find('&').expect("the encoding uses an entity");
    for max_bytes in entity_start + 1..encoded.len() {
        let bounded = bounded_encoded_scalar("a<b", max_bytes);
        assert!(
            !bounded.text[bounded.text.rfind('&').unwrap_or(0)..].is_empty(),
            "no dangling fragment at {max_bytes}",
        );
        assert!(
            bounded.text.matches('&').count() == bounded.text.matches(';').count(),
            "every entity kept is a whole one at {max_bytes}: {}",
            bounded.text,
        );
    }
}

#[test]
fn an_entity_that_fits_whole_is_kept_whole() {
    let encoded = ModelScalar::encode("<").into_string();
    let bounded = bounded_encoded_scalar("<", encoded.len());
    assert_eq!(bounded.text, encoded);
    assert!(!bounded.was_cut());
}

#[test]
fn a_cut_never_splits_a_character() {
    let bounded = bounded_encoded_scalar("aé", 2);
    assert_eq!(bounded.text, "a");
    assert_eq!(bounded.observed_bytes, 3);
    assert!(bounded.was_cut());
}

#[test]
fn a_bound_of_nothing_keeps_nothing_and_still_reports_the_length() {
    let bounded = bounded_encoded_scalar("plain text", 0);
    assert!(bounded.text.is_empty());
    assert_eq!(bounded.observed_bytes, 10);
    assert!(bounded.was_cut());
}
