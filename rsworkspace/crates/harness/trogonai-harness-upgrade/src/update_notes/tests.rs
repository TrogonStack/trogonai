use super::*;

fn url(destination: &Destination) -> String {
    let mut out = String::new();
    destination.write_url(&mut out).expect("a valid destination URL");
    out
}

fn hyperlink(destination: &Destination) -> String {
    let mut out = String::new();
    destination
        .write_hyperlink_label(&mut out)
        .expect("a valid destination hyperlink");
    out
}

#[test]
fn stable_destination_uses_the_owned_release_notes() {
    let value = destination(Channel::Stable, "v0.0.8", "", "").expect("a stable destination");
    assert_eq!(value.kind(), Kind::Notes);
    assert_eq!(url(&value), "https://github.com/TrogonStack/trogonai/releases");
}

#[test]
fn dev_destination_uses_compare_range_when_both_revisions_are_valid() {
    let value = destination(
        Channel::Dev,
        "0.0.8",
        "1111111111111111111111111111111111111111",
        "abcdef0123456789abcdef0123456789abcdef01",
    )
    .expect("a dev destination");
    assert_eq!(value.kind(), Kind::Changes);
    assert_eq!(
        url(&value),
        "https://github.com/TrogonStack/trogonai/compare/1111111111111111111111111111111111111111...abcdef0123456789abcdef0123456789abcdef01"
    );
}

#[test]
fn dev_destination_falls_back_to_the_installed_commit() {
    let value = destination(
        Channel::Dev,
        "0.0.8",
        "unknown",
        "abcdef0123456789abcdef0123456789abcdef01",
    )
    .expect("a dev destination");
    assert_eq!(
        url(&value),
        "https://github.com/TrogonStack/trogonai/commit/abcdef0123456789abcdef0123456789abcdef01"
    );
}

#[test]
fn dev_destination_treats_a_short_previous_revision_as_the_same_commit() {
    let value = destination(
        Channel::Dev,
        "0.0.8",
        "abcdef012345",
        "abcdef0123456789abcdef0123456789abcdef01",
    )
    .expect("a dev destination");
    assert_eq!(
        url(&value),
        "https://github.com/TrogonStack/trogonai/commit/abcdef0123456789abcdef0123456789abcdef01"
    );
}

#[test]
fn destination_links_only_the_label_not_its_parentheses() {
    let stable = destination(Channel::Stable, "0.0.8", "", "").expect("a stable destination");
    let dev = destination(
        Channel::Dev,
        "0.0.8",
        "1111111111111111111111111111111111111111",
        "abcdef0123456789abcdef0123456789abcdef01",
    )
    .expect("a dev destination");

    assert_eq!(
        hyperlink(&stable),
        "(\x1b]8;;https://github.com/TrogonStack/trogonai/releases\x1b\\\
         \x1b[4mnotes\x1b[24m\x1b]8;;\x1b\\)"
    );
    assert_eq!(
        hyperlink(&dev),
        "(\x1b]8;;https://github.com/TrogonStack/trogonai/compare/1111111111111111111111111111111111111111...abcdef0123456789abcdef0123456789abcdef01\x1b\\\
         \x1b[4mchanges\x1b[24m\x1b]8;;\x1b\\)"
    );
}

#[test]
fn invalid_build_identity_has_no_destination() {
    assert!(destination(Channel::Stable, "dev", "", "").is_none());
    assert!(destination(Channel::Dev, "0.0.8", "", "not-a-revision").is_none());
}
