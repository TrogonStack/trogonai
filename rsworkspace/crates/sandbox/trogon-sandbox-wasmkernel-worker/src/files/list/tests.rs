use super::*;

#[test]
fn names_with_newlines_and_links_are_read_back() {
    let output = b"2\n81a4 5 100\na1ff 3 200\n./a\nb\0\0./sub/link\0to\n\0\x31\n41ed 0 300\n./dir\0\0";
    let entries = entries(output);
    let seen: Vec<_> = entries
        .iter()
        .map(|entry| {
            (
                entry.path.as_str(),
                entry.name.as_str(),
                entry.kind,
                entry.symlink_target.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("a\nb", "a\nb", FileKind::File, None),
            ("sub/link", "link", FileKind::Symlink, Some("to\n")),
            ("dir", "dir", FileKind::Directory, None),
        ]
    );
    let first = entries
        .first()
        .map(|entry| (entry.size, entry.mode, entry.modified_unix_ms));
    assert_eq!(first, Some((5, Some(0o644), Some(100_000))));
}

#[test]
fn a_listing_that_is_cut_or_made_up_ends_where_it_stops_making_sense() {
    let whole: &[u8] = b"1\n81a4 5 100\n./a\0\0";
    for rest in [
        &b"1\n81a4 5 1"[..],
        b"1\n81a4 5 100\n./b\0",
        b"99999999999\n",
        b"-1\n",
        b"1\nzz 5 100\n./b\0\0",
        b"no listing",
    ] {
        assert_eq!(entries(&[whole, rest].concat()).len(), 1, "{rest:?}");
    }
}
