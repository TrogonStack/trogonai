use super::{InvalidName, served};

#[test]
fn a_malformed_name_is_refused_rather_than_absent() {
    for name in ["", "../safety", "Safety", "safety.md", &"a".repeat(65)] {
        assert_eq!(served(name), Err(InvalidName), "{name:?}");
    }
}

#[test]
fn a_well_formed_name_is_served_or_absent() {
    assert!(served("safety").is_ok_and(|text| text.is_some_and(|text| !text.is_empty())));
    assert_eq!(served("not-a-part"), Ok(None));
}
