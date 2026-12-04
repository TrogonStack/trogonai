use super::*;

use crate::scratch::TempTree;
use futures_executor::block_on;
use trogonai_harness_host::FileReadLimit;

#[test]
fn bounded_native_prefix_preserves_zero_exact_and_past_eof() {
    let tree = TempTree::new("prefix-bounds");
    let path = tree.path("file");
    fs::write(&path, b"abcdef").unwrap();
    for (limit, expected) in [
        (0, &b""[..]),
        (3, &b"abc"[..]),
        (6, &b"abcdef"[..]),
        (99, &b"abcdef"[..]),
    ] {
        assert_eq!(
            block_on(NativeFileSystem.read_prefix_bounded(&path, FileReadLimit::new(limit))).unwrap(),
            expected,
        );
    }
}

#[test]
fn zero_native_prefix_still_rejects_missing_and_directory_paths() {
    let tree = TempTree::new("prefix-invalid");
    let missing = tree.path("missing");
    let result = block_on(NativeFileSystem.read_prefix_bounded(&missing, FileReadLimit::new(0)));
    assert!(matches!(result, Err(FsError::NotFound(path)) if path == missing));
    let result = block_on(NativeFileSystem.read_prefix_bounded(tree.root(), FileReadLimit::new(0)));
    assert!(matches!(result, Err(FsError::WrongKind(path)) if path == tree.root()));
}

#[cfg(unix)]
#[test]
fn bounded_native_prefix_resolves_links_without_acquiring_the_tail() {
    let tree = TempTree::new("prefix-link");
    fs::write(tree.path("actual"), b"abcdef").unwrap();
    std::os::unix::fs::symlink(tree.path("actual"), tree.path("link")).unwrap();
    assert_eq!(
        block_on(NativeFileSystem.read_prefix_bounded(&tree.path("link"), FileReadLimit::new(2))).unwrap(),
        b"ab",
    );
}

#[cfg(unix)]
#[test]
fn zero_native_prefix_rejects_a_dangling_link() {
    let tree = TempTree::new("prefix-dangling");
    std::os::unix::fs::symlink(tree.path("missing"), tree.path("link")).unwrap();
    assert!(matches!(
        block_on(NativeFileSystem.read_prefix_bounded(&tree.path("link"), FileReadLimit::new(0))),
        Err(FsError::NotFound(_)),
    ));
}
