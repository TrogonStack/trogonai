use super::{Emoji, PICKER_IDS, catalog};

#[test]
fn picker_glyphs_match_their_stored_reaction_ids() -> Result<(), crate::thread_error::ThreadError> {
    assert_eq!(catalog().count(), PICKER_IDS.len());
    for (id, glyph) in catalog() {
        assert_eq!(Emoji::try_from(glyph.to_owned())?.as_str(), id, "{glyph}");
        let unqualified = glyph.replace('\u{fe0f}', "");
        assert_eq!(Emoji::try_from(unqualified)?.as_str(), id, "{glyph}");
    }
    Ok(())
}

#[test]
fn existing_aliases_and_custom_ids_keep_their_meaning() -> Result<(), crate::thread_error::ThreadError> {
    for (value, id) in [
        (" :+1: ", "thumbs_up"),
        ("❤\u{fe0f}", "heart"),
        ("✔\u{fe0f}", "check"),
        ("✖\u{fe0f}", "x"),
        ("😆", "laugh"),
        ("🥳", "party"),
        ("?", "question"),
        ("cry", "cry"),
        ("large_blue_circle", "blue_circle"),
        ("😢", "sad"),
        ("roll_eyes", "roll_eyes"),
        ("ship_it", "ship_it"),
    ] {
        assert_eq!(Emoji::try_from(value.to_owned())?.as_str(), id, "{value}");
    }
    assert!(Emoji::try_from("not a reaction".to_owned()).is_err());
    assert!(Emoji::try_from("🐈".to_owned()).is_err());
    Ok(())
}
