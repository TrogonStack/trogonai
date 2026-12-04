use super::*;

#[test]
fn a_path_with_spaces_hashes_and_non_ascii_survives_the_round_trip() {
    let path = Path::new("/work/my crate/src/caf\u{e9}#1.rs");
    let uri = path_to_uri(path).expect("an absolute path has a uri");
    assert_eq!(uri, "file:///work/my%20crate/src/caf%C3%A9%231.rs");
    assert_eq!(uri_to_path(&uri).as_deref(), Some(path));
}

#[test]
fn a_relative_path_has_no_uri() {
    assert_eq!(path_to_uri(Path::new("src/lib.rs")), None);
}

#[test]
fn only_local_file_uris_become_paths() {
    assert_eq!(
        uri_to_path("file://localhost/a/b.rs").as_deref(),
        Some(Path::new("/a/b.rs"))
    );
    assert_eq!(uri_to_path("FILE:///a/b.rs").as_deref(), Some(Path::new("/a/b.rs")));
    for refused in [
        "untitled:Untitled-1",
        "file://other-host/a.rs",
        "file:///a/%ZZ.rs",
        "file:///a/%00.rs",
        "file:///a/%FF.rs",
        "https://example.com/a.rs",
    ] {
        assert_eq!(uri_to_path(refused), None, "{refused}");
    }
}

#[test]
fn a_query_or_fragment_is_not_part_of_the_path() {
    assert_eq!(uri_to_path("file:///a/b.rs#L3").as_deref(), Some(Path::new("/a/b.rs")));
}
