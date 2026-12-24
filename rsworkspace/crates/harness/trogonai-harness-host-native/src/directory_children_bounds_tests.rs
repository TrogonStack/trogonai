//! Bounded acquisition from held native directory descriptors.

use super::*;
use crate::scratch::TempTree;
use futures_executor::block_on;
use std::cell::Cell;
use std::num::NonZeroUsize;

#[derive(Clone, Copy)]
struct Record {
    name: &'static [u8],
    kind: Option<FileType>,
}

impl DirectoryRecord for Record {
    fn name_bytes(&self) -> &[u8] {
        self.name
    }
    fn listed_kind(&self) -> FileType {
        self.kind.expect("lookahead must not inspect kind")
    }
}

fn record(name: &'static [u8]) -> Result<Record, Errno> {
    Ok(Record {
        name,
        kind: Some(FileType::RegularFile),
    })
}

fn limit(value: usize) -> DirectoryEntryLimit {
    DirectoryEntryLimit::new(NonZeroUsize::new(value).expect("positive limit"))
}

fn collect(
    records: impl IntoIterator<Item = Result<Record, Errno>>,
    cap: usize,
) -> Result<DirectoryChildrenBatch, FsError> {
    collect_children_bounded(records, limit(cap), Path::new("/held"), |_, _| Ok(FileKind::File))
}

#[test]
fn empty_and_exact_raw_capacity_reach_complete() {
    for records in [vec![], vec![record(b"one"), record(b"two")]] {
        let batch = collect(records, 2).expect("complete acquisition");
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    }
    assert_eq!(
        collect([record(b"one"), record(b"two")], 2)
            .expect("exact")
            .entries()
            .len(),
        2
    );
}

#[test]
fn actual_child_lookahead_stops_before_kind_resolution_or_further_records() {
    let observed = Cell::new(0);
    let records = [
        record(b"."),
        record(b"one"),
        record(b".."),
        record(b"two"),
        Ok(Record {
            name: b"lookahead",
            kind: None,
        }),
        Err(Errno::IO),
    ]
    .into_iter()
    .inspect(|_| observed.set(observed.get() + 1));
    let resolved = Cell::new(0);
    let batch = collect_children_bounded(records, limit(2), Path::new("/held"), |_, _| {
        resolved.set(resolved.get() + 1);
        Ok(FileKind::File)
    })
    .expect("limited acquisition");
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert_eq!(batch.entries().len(), 2);
    assert_eq!(batch.raw_entries(), 2);
    assert_eq!(observed.get(), 5);
    assert_eq!(resolved.get(), 2);
}

#[test]
fn opaque_retained_names_spend_raw_capacity_without_kind_resolution() {
    let batch = collect_children_bounded(
        [
            record(b"\xff"),
            Ok(Record {
                name: b"normal",
                kind: None,
            }),
        ],
        limit(1),
        Path::new("/held"),
        |_, _| panic!("opaque and lookahead records must not probe kinds"),
    )
    .expect("limited opaque acquisition");
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert!(batch.entries().is_empty());
    assert_eq!(batch.raw_entries(), 1);
    let complete = collect([record(b"\xff"), record(b"normal")], 2).expect("complete");
    assert_eq!(complete.coverage(), DirectoryCoverage::Complete);
    assert_eq!(complete.entries()[0].name, "normal");
    assert_eq!(complete.raw_entries(), 2);
}

#[test]
fn opaque_lookahead_is_not_hidden_by_utf8_projection() {
    let batch = collect(
        [
            record(b"normal"),
            Ok(Record {
                name: b"\xff",
                kind: None,
            }),
        ],
        1,
    )
    .expect("limited");
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert_eq!(batch.entries().len(), 1);
}

#[test]
fn administrative_duplicates_fail_after_finite_work() {
    for name in [b".".as_slice(), b"..".as_slice()] {
        let observed = Cell::new(0);
        let records = std::iter::repeat_with(|| record(name)).inspect(|_| observed.set(observed.get() + 1));
        assert!(matches!(collect(records, 1), Err(FsError::Other { .. })));
        assert_eq!(observed.get(), 2);
    }
}

#[test]
fn observed_iterator_errors_fail_even_at_the_lookahead_position() {
    for records in [vec![Err(Errno::IO)], vec![record(b"one"), Err(Errno::IO)]] {
        assert!(matches!(collect(records, 1), Err(FsError::Other { .. })));
    }
}

#[test]
fn retained_kind_resolution_errors_fail_the_batch() {
    let result = collect_children_bounded(
        [Ok(Record {
            name: b"unknown",
            kind: Some(FileType::Unknown),
        })],
        limit(1),
        Path::new("/held"),
        |name, kind| {
            assert_eq!(name, "unknown");
            assert_eq!(kind, FileType::Unknown);
            Err(FsError::PermissionDenied(PathBuf::from("/held/unknown")))
        },
    );
    assert!(matches!(result, Err(FsError::PermissionDenied(_))));
}

fn opened(path: &Path) -> NativeDirectory {
    NativeDirectory::from_open_dir(File::open(path).expect("open directory"), path.to_path_buf())
}

#[test]
fn native_empty_exact_and_over_capacity_acquisitions_are_independent() {
    let tree = TempTree::new("bounded-native-children");
    let held = opened(tree.root());
    assert_eq!(
        block_on(held.children_bounded(limit(2))).expect("empty").coverage(),
        DirectoryCoverage::Complete
    );
    for name in ["one", "two"] {
        std::fs::write(tree.path(name), b"").expect("file");
    }
    for _ in 0..2 {
        let batch = block_on(held.children_bounded(limit(2))).expect("exact");
        assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
        assert_eq!(batch.entries().len(), 2);
    }
    std::fs::write(tree.path("three"), b"").expect("extra file");
    let batch = block_on(held.children_bounded(limit(2))).expect("limited");
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert_eq!(batch.entries().len(), 2);
}

#[test]
fn native_bounded_children_preserve_unfollowed_kinds() {
    let tree = TempTree::new("bounded-native-kinds");
    std::fs::write(tree.path("file"), b"").expect("file");
    std::fs::create_dir(tree.path("directory")).expect("directory");
    std::os::unix::fs::symlink("directory", tree.path("link")).expect("link");
    std::os::unix::fs::symlink("missing", tree.path("dangling")).expect("dangling");
    let batch = block_on(opened(tree.root()).children_bounded(limit(4))).expect("complete kinds");
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    let mut entries = batch.into_entries();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        entries,
        vec![
            ChildEntry {
                name: "dangling".to_owned(),
                kind: FileKind::SymLink
            },
            ChildEntry {
                name: "directory".to_owned(),
                kind: FileKind::Directory
            },
            ChildEntry {
                name: "file".to_owned(),
                kind: FileKind::File
            },
            ChildEntry {
                name: "link".to_owned(),
                kind: FileKind::SymLink
            }
        ]
    );
}

#[test]
fn ancestor_rename_and_retarget_do_not_redirect_held_children() {
    let tree = TempTree::new("bounded-native-retarget");
    std::fs::create_dir_all(tree.path("ancestor/inner")).expect("original directory");
    std::fs::create_dir_all(tree.path("replacement/inner")).expect("replacement directory");
    std::fs::write(tree.path("ancestor/inner/original"), b"").expect("original child");
    std::fs::write(tree.path("replacement/inner/foreign"), b"").expect("foreign child");
    let held = opened(&tree.path("ancestor/inner"));
    let identity = block_on(held.identity()).expect("held identity");
    std::fs::rename(tree.path("ancestor"), tree.path("parked")).expect("rename ancestor");
    std::os::unix::fs::symlink("replacement", tree.path("ancestor")).expect("retarget ancestor");
    assert!(tree.path("ancestor/inner/foreign").is_file());
    let batch = block_on(held.children_bounded(limit(1))).expect("held listing");
    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
    assert_eq!(
        batch.entries(),
        &[ChildEntry {
            name: "original".to_owned(),
            kind: FileKind::File
        }]
    );
    assert_eq!(block_on(held.identity()).expect("same held identity"), identity);
}

#[cfg(target_os = "linux")]
#[test]
fn physical_opaque_native_children_spend_capacity_before_projection() {
    let tree = TempTree::new("bounded-native-opaque");
    std::fs::write(tree.root().join(OsStr::from_bytes(b"\xff")), b"").expect("opaque file");
    std::fs::write(tree.path("normal"), b"").expect("normal file");
    let held = opened(tree.root());
    let batch = block_on(held.children_bounded(limit(1))).expect("limited raw inventory");
    assert_eq!(batch.coverage(), DirectoryCoverage::Limited);
    assert!(batch.entries().len() <= 1);
    let complete = block_on(held.children_bounded(limit(2))).expect("complete raw inventory");
    assert_eq!(complete.coverage(), DirectoryCoverage::Complete);
    assert_eq!(
        complete.entries(),
        &[ChildEntry {
            name: "normal".to_owned(),
            kind: FileKind::File
        }]
    );
}
