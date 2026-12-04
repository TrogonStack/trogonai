use super::*;

fn workspace() -> (tempdir::Dir, PathBuf) {
    let dir = tempdir::Dir::new();
    std::fs::write(dir.path().join("note.txt"), "x").expect("file");
    let root = dir.path().canonicalize().expect("root");
    (dir, root)
}

mod tempdir;

#[test]
fn only_http_and_https_urls_pass() {
    let (_dir, root) = workspace();
    for ok in ["http://example.com/a?b=1", "https://example.com", "HTTPS://example.com"] {
        assert_eq!(resolve(ok, &root, None).as_deref(), Ok(ok), "{ok}");
    }
    for bad in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,x",
        "vscode://open",
        "ftp://example.com",
        "mailto:a@b.c",
        "https://",
        "http:///path",
        "https://exa mple.com",
        "https://example.com/\n",
        "",
    ] {
        assert_eq!(resolve(bad, &root, None), Err(OpenError::InvalidUrl), "{bad:?}");
    }
}

#[test]
fn paths_resolve_to_existing_absolute_locations() {
    let (_dir, root) = workspace();
    let expected = root.join("note.txt").to_str().expect("utf8").to_owned();
    assert_eq!(resolve("note.txt", &root, None), Ok(expected.clone()));
    assert_eq!(resolve("./note.txt", &root, None), Ok(expected.clone()));
    assert_eq!(resolve(&expected, &root, None), Ok(expected.clone()));
    assert_eq!(resolve("~/note.txt", &root, Some(&root)), Ok(expected));
    assert_eq!(resolve("missing.txt", &root, None), Err(OpenError::Failed));
    assert_eq!(resolve("~/note.txt", &root, None), Err(OpenError::Failed));
}

#[test]
fn a_path_that_starts_with_a_dash_is_never_an_option() {
    let (dir, root) = workspace();
    std::fs::write(dir.path().join("-a"), "x").expect("file");
    let resolved = resolve("-a", &root, None).expect("path");
    assert!(resolved.starts_with('/'), "{resolved}");
}
