use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

async fn read_bounded(files: &dyn FileSystem, path: &Path, max: u64, link: FinalLink) -> Bounded {
    let mut budget = DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = DiscoveryCoverage::default();
    let cancel = CancelToken::new();
    ReadContext::new(files, &mut budget, &mut coverage, &cancel)
        .read(path, max, link)
        .await
        .unwrap()
}

#[test]
fn content_missing_oversize_directory_and_link_outcomes_are_told_apart() {
    let files = MemoryFileSystem::new()
        .with_file("/w/small", "abc")
        .with_directory("/w/dir")
        .with_link("/w/link", "/w/small");
    let read = |path: &str, max: u64, link: FinalLink| block_on(read_bounded(&files, Path::new(path), max, link));

    assert_eq!(
        read("/w/small", 3, FinalLink::Refuse),
        Bounded::Content(b"abc".to_vec())
    );
    assert_eq!(read("/w/absent", 16, FinalLink::Refuse), Bounded::Missing);
    assert_eq!(read("/w/small", 2, FinalLink::Refuse), Bounded::Unavailable);
    assert_eq!(read("/w/dir", 16, FinalLink::Refuse), Bounded::Unavailable);
    assert_eq!(read("/w/link", 16, FinalLink::Refuse), Bounded::Unavailable);
    assert_eq!(
        read("/w/link", 16, FinalLink::Follow),
        Bounded::Content(b"abc".to_vec())
    );
}
