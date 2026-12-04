use super::*;

use crate::FileReadLimit;
use futures_executor::block_on;

#[test]
fn bounded_memory_ranges_preserve_offsets_zero_and_eof() {
    block_on(async {
        let files = MemoryFileSystem::new().with_file("/w/file", "abcdef");
        for (offset, limit, expected) in [
            (0, 0, &b""[..]),
            (2, 3, &b"cde"[..]),
            (4, usize::MAX, &b"ef"[..]),
            (6, 3, &b""[..]),
            (u64::MAX, usize::MAX, &b""[..]),
        ] {
            assert_eq!(
                files
                    .read_range_bounded(Path::new("/w/file"), offset, FileReadLimit::new(limit))
                    .await
                    .unwrap(),
                expected,
            );
        }
    });
}

#[test]
fn bounded_memory_range_resolves_parent_links_before_slicing() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/actual/file", "abcdef")
            .with_link("/w/link", "/w/actual");
        assert_eq!(
            files
                .read_range_bounded(Path::new("/w/link/../actual/file"), 2, FileReadLimit::new(2))
                .await
                .unwrap(),
            b"cd",
        );
    });
}

#[test]
fn zero_and_past_end_memory_ranges_still_check_kind_and_access() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w/dir")
            .with_file("/w/refused", "secret")
            .with_refused("/w/refused")
            .with_link("/w/dangling", "/missing");
        for offset in [0, u64::MAX] {
            assert!(matches!(
                files
                    .read_range_bounded(Path::new("/w/dir"), offset, FileReadLimit::new(0))
                    .await,
                Err(FsError::WrongKind(_))
            ));
            assert!(matches!(
                files
                    .read_range_bounded(Path::new("/w/refused"), offset, FileReadLimit::new(0))
                    .await,
                Err(FsError::PermissionDenied(_))
            ));
            for name in ["/w/missing", "/w/dangling"] {
                assert!(matches!(
                    files
                        .read_range_bounded(Path::new(name), offset, FileReadLimit::new(0))
                        .await,
                    Err(FsError::NotFound(_))
                ));
            }
        }
    });
}

#[test]
fn bounded_memory_range_checks_link_and_landing_permissions() {
    block_on(async {
        for refused in ["/w/link", "/w/actual"] {
            let files = MemoryFileSystem::new()
                .with_file("/w/actual", "abcdef")
                .with_link("/w/link", "/w/actual")
                .with_refused(refused);
            assert!(matches!(
                files
                    .read_range_bounded(Path::new("/w/link"), 2, FileReadLimit::new(2))
                    .await,
                Err(FsError::PermissionDenied(_))
            ));
        }
    });
}
