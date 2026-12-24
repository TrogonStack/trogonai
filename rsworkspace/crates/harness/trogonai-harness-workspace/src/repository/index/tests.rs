use super::build::{TestEntry, build_index};
use super::*;

fn parse_index(data: &[u8], hash: HashFormat) -> Result<Vec<IndexEntry>, IndexUnavailable> {
    let mut budget = crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    super::parse_index(data, hash, &mut budget.repository, &CancelToken::new())
}

fn paths(entries: &[IndexEntry]) -> Vec<(&str, bool)> {
    entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.gitlink))
        .collect()
}

#[test]
fn versions_two_to_four_both_hashes_gitlinks_and_unmerged_paths_are_read() {
    let entries = [
        TestEntry::file("a.txt"),
        TestEntry {
            path: "conflict",
            mode: 0o100_644,
            stage: 1,
        },
        TestEntry {
            path: "conflict",
            mode: 0o100_644,
            stage: 2,
        },
        TestEntry {
            path: "conflict",
            mode: 0o100_644,
            stage: 3,
        },
        TestEntry::with_mode("dir/deep/file.zig", 0o100_755),
        TestEntry::with_mode("dir/deep/link", 0o120_000),
        TestEntry::gitlink("mod"),
    ];
    for version in [2, 3, 4] {
        for hash in [HashFormat::Sha1, HashFormat::Sha256] {
            let data = build_index(version, hash, &entries, b"TREE\0\0\0\x02ab");
            let parsed = parse_index(&data, hash).unwrap();
            assert_eq!(
                paths(&parsed),
                vec![
                    ("a.txt", false),
                    ("conflict", false),
                    ("dir/deep/file.zig", false),
                    ("dir/deep/link", false),
                    ("mod", true),
                ],
                "version={version} hash={hash:?}"
            );
        }
    }
}

#[test]
fn truncated_hostile_and_unsupported_indexes_are_refused() {
    let entries = [TestEntry::file("a.txt"), TestEntry::file("b/c.txt")];
    let good = build_index(2, HashFormat::Sha1, &entries, b"");
    assert_eq!(
        paths(&parse_index(&good, HashFormat::Sha1).unwrap()),
        vec![("a.txt", false), ("b/c.txt", false)]
    );

    for len in 0..good.len() - 1 {
        assert!(parse_index(&good[..len], HashFormat::Sha1).is_err(), "len={len}");
    }
    let mut bad_signature = good.clone();
    bad_signature[0] = b'X';
    assert_eq!(
        parse_index(&bad_signature, HashFormat::Sha1),
        Err(IndexUnavailable::Signature)
    );
    let mut bad_version = good.clone();
    bad_version[4..8].copy_from_slice(&9_u32.to_be_bytes());
    assert_eq!(
        parse_index(&bad_version, HashFormat::Sha1),
        Err(IndexUnavailable::Version)
    );
    let mut huge_count = good.clone();
    huge_count[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(
        parse_index(&huge_count, HashFormat::Sha1),
        Err(IndexUnavailable::Truncated)
    );

    let split = build_index(2, HashFormat::Sha1, &entries, b"link\0\0\0\0");
    assert_eq!(parse_index(&split, HashFormat::Sha1), Err(IndexUnavailable::Split));
    let sparse = build_index(2, HashFormat::Sha1, &entries, b"sdir\0\0\0\0");
    assert_eq!(parse_index(&sparse, HashFormat::Sha1), Err(IndexUnavailable::Sparse));
    let oversized = build_index(2, HashFormat::Sha1, &entries, b"TREE\x7f\xff\xff\xff");
    assert_eq!(
        parse_index(&oversized, HashFormat::Sha1),
        Err(IndexUnavailable::Truncated)
    );

    let mut bad_prefix = build_index(4, HashFormat::Sha1, &entries, b"");
    let suffix = bad_prefix.windows(7).position(|window| window == b"b/c.txt").unwrap();
    bad_prefix[suffix - 1] = 0x7f;
    assert_eq!(
        parse_index(&bad_prefix, HashFormat::Sha1),
        Err(IndexUnavailable::Prefix)
    );
}
