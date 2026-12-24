use trogonai_harness_types::time::UnixMillis;

use super::*;

#[test]
fn a_truncated_ranking_scan_does_not_publish_rows() {
    let mut scan = RankingScan {
        cache: LoadedCatalog::default(),
        rows: Vec::new(),
        remaining_bytes: 0,
        publishable: true,
        reused: 0,
        refreshed: 0,
    };
    scan.observe(
        [1; 32],
        SessionId::new("01HZABCDEFGHIJKLMNOP").expect("a session id"),
        WorkspaceRoot::new("/workspace").expect("a root"),
        UnixMillis::new(20),
        EventIdentifier::from_bytes([0x11; 16]),
    );
    assert!(!scan.publishable);
    assert!(scan.rows.is_empty());
}
