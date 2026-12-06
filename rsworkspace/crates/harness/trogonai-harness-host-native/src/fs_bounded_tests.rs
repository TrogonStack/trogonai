use super::*;

use std::cell::Cell;
use std::num::NonZeroUsize;

use crate::scratch::TempTree;
use futures_executor::block_on;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

fn limit(entries: usize) -> DirectoryEntryLimit {
    DirectoryEntryLimit::new(NonZeroUsize::new(entries).unwrap())
}

#[test]
fn an_empty_native_directory_is_complete() {
    let tree = TempTree::new("bounded-empty");
    let batch = block_on(NativeFileSystem.read_dir_bounded(tree.root(), limit(2))).unwrap();
    assert!(batch.entries().is_empty());
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
}

#[test]
fn exactly_the_retention_limit_is_complete_and_sorted() {
    let tree = TempTree::new("bounded-exact");
    for name in ["c.txt", "a.txt", "b.txt"] {
        fs::write(tree.path(name), b"entry").unwrap();
    }
    let batch = block_on(NativeFileSystem.read_dir_bounded(tree.root(), limit(3))).unwrap();
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    assert_eq!(
        batch.entries(),
        [tree.path("a.txt"), tree.path("b.txt"), tree.path("c.txt")]
    );
}

#[test]
fn a_limited_native_batch_sorts_only_a_retained_subset_of_immediate_children() {
    let tree = TempTree::new("bounded-limited");
    let names = ["z.txt", "a.txt", "m.txt", "b.txt"];
    for name in names {
        fs::write(tree.path(name), b"entry").unwrap();
    }
    let batch = block_on(NativeFileSystem.read_dir_bounded(tree.root(), limit(2))).unwrap();
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert_eq!(batch.entries().len(), 2);
    assert!(batch.entries().windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(
        batch
            .entries()
            .iter()
            .all(|path| path.parent() == Some(tree.root()) && names.iter().any(|name| path == &tree.path(name)))
    );
}

#[test]
fn invalid_native_directory_roots_keep_their_filesystem_error() {
    let tree = TempTree::new("bounded-invalid");
    let missing = tree.path("missing");
    assert!(matches!(
        block_on(NativeFileSystem.read_dir_bounded(&missing, limit(1))),
        Err(FsError::NotFound(path)) if path == missing
    ));
    let file = tree.path("file");
    fs::write(&file, b"entry").unwrap();
    assert!(matches!(
        block_on(NativeFileSystem.read_dir_bounded(&file, limit(1))),
        Err(FsError::WrongKind(path)) if path == file
    ));
}

#[test]
fn collection_stops_after_one_lookahead_without_converting_it_to_a_path() {
    let advanced = Cell::new(0usize);
    let retained = Cell::new(0usize);
    let entries = std::iter::from_fn(|| {
        let next = advanced.get();
        assert!(next < 4, "the iterator must stop at one lookahead");
        advanced.set(next + 1);
        Some(Ok(next))
    });
    let batch = collect_directory_batch(entries, limit(3), |number| {
        retained.set(retained.get() + 1);
        PathBuf::from(number.to_string())
    })
    .unwrap();
    assert_eq!(advanced.get(), 4);
    assert_eq!(retained.get(), 3);
    assert_eq!(batch.entries().len(), 3);
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
}

#[test]
fn exact_iterator_exhaustion_keeps_all_entries_and_complete_coverage() {
    let advanced = Cell::new(0usize);
    let entries = ["z", "a", "m"].into_iter().map(|name| {
        advanced.set(advanced.get() + 1);
        Ok(name)
    });
    let batch = collect_directory_batch(entries, limit(3), PathBuf::from).unwrap();
    assert_eq!(advanced.get(), 3);
    assert_eq!(
        batch.entries(),
        [PathBuf::from("a"), PathBuf::from("m"), PathBuf::from("z")]
    );
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
}

#[test]
fn an_iterator_error_before_the_limit_discards_partial_coverage() {
    let entries = [Ok("first"), Err(io::Error::from(io::ErrorKind::PermissionDenied))];
    let error = collect_directory_batch(entries, limit(3), PathBuf::from).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn an_error_in_the_lookahead_is_not_reported_as_a_successful_limited_batch() {
    let entries = [Ok("first"), Err(io::Error::from(io::ErrorKind::Interrupted))];
    let error = collect_directory_batch(entries, limit(1), PathBuf::from).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn the_retained_subset_is_not_replaced_with_global_lexical_first_entries() {
    let entries = [Ok("z"), Ok("m"), Ok("a")];
    let batch = collect_directory_batch(entries, limit(2), PathBuf::from).unwrap();
    assert_eq!(batch.entries(), [PathBuf::from("m"), PathBuf::from("z")]);
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
}

#[cfg(target_os = "linux")]
#[test]
fn native_non_utf8_child_names_are_retained_before_presentation_filtering() {
    let tree = TempTree::new("bounded-native-name");
    let path = tree.root().join(OsString::from_vec(vec![b'n', 0xff]));
    fs::write(&path, b"entry").unwrap();
    let batch = block_on(NativeFileSystem.read_dir_bounded(tree.root(), limit(1))).unwrap();
    assert_eq!(batch.entries(), [path]);
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
}

#[cfg(unix)]
#[test]
fn opaque_child_names_spend_the_retention_budget_before_presentation_filtering() {
    let opaque = PathBuf::from(OsString::from_vec(vec![b'n', 0xff]));
    assert!(opaque.to_str().is_none());
    let entries = [Ok(opaque.clone()), Ok(PathBuf::from("visible"))];
    let batch = collect_directory_batch(entries, limit(1), std::convert::identity).unwrap();
    assert_eq!(batch.entries(), [opaque]);
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
}

#[cfg(unix)]
#[test]
fn a_native_dangling_child_link_is_returned_without_resolving_its_target() {
    let tree = TempTree::new("bounded-link");
    let link = tree.path("link");
    std::os::unix::fs::symlink(tree.path("absent"), &link).unwrap();
    let batch = block_on(NativeFileSystem.read_dir_bounded(tree.root(), limit(1))).unwrap();
    assert_eq!(batch.entries(), [link]);
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
}
