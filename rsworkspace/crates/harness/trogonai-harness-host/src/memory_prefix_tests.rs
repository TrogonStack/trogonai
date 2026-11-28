use super::*;

use crate::FileReadLimit;
use futures_executor::block_on;

#[test]
fn bounded_memory_prefix_preserves_zero_exact_and_past_eof() {
    block_on(async {
        let files = MemoryFileSystem::new().with_file("/w/file", "abcdef");
        for (limit, expected) in [
            (0, &b""[..]),
            (3, &b"abc"[..]),
            (6, &b"abcdef"[..]),
            (99, &b"abcdef"[..]),
        ] {
            assert_eq!(
                files
                    .read_prefix_bounded(Path::new("/w/file"), FileReadLimit::new(limit))
                    .await
                    .unwrap(),
                expected,
            );
        }
    });
}

#[test]
fn bounded_memory_prefix_follows_the_same_link_and_parent_resolution_as_read() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/actual/file", "abcdef")
            .with_link("/w/link", "/w/actual");
        let path = Path::new("/w/link/../actual/file");
        let full = files.read(path).await.unwrap();
        assert_eq!(
            files.read_prefix_bounded(path, FileReadLimit::new(3)).await.unwrap(),
            full[..3]
        );
    });
}

#[test]
fn zero_memory_prefix_still_validates_missing_and_refused_paths() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_file("/w/refused", "secret")
            .with_refused("/w/refused");
        let result = files
            .read_prefix_bounded(Path::new("/w/missing"), FileReadLimit::new(0))
            .await;
        assert!(matches!(result, Err(FsError::NotFound(path)) if path == Path::new("/w/missing")));
        let result = files
            .read_prefix_bounded(Path::new("/w/refused"), FileReadLimit::new(0))
            .await;
        assert!(matches!(result, Err(FsError::PermissionDenied(path)) if path == Path::new("/w/refused")));
    });
}

#[test]
fn bounded_memory_prefix_checks_both_link_and_landing_permissions() {
    block_on(async {
        for refused in ["/w/link", "/w/actual"] {
            let files = MemoryFileSystem::new()
                .with_file("/w/actual", "secret")
                .with_link("/w/link", "/w/actual")
                .with_refused(refused);
            let result = files
                .read_prefix_bounded(Path::new("/w/link"), FileReadLimit::new(2))
                .await;
            assert!(matches!(result, Err(FsError::PermissionDenied(_))), "{refused}");
        }
    });
}

#[test]
fn bounded_memory_prefix_preserves_directory_and_dangling_link_read_errors() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w/dir")
            .with_link("/w/dangling", "/gone");
        for path in [Path::new("/w/dir"), Path::new("/w/dangling")] {
            let ordinary = files.read(path).await;
            let bounded = files.read_prefix_bounded(path, FileReadLimit::new(0)).await;
            assert!(matches!(ordinary, Err(FsError::NotFound(_))));
            assert!(matches!(bounded, Err(FsError::NotFound(_))));
        }
    });
}
