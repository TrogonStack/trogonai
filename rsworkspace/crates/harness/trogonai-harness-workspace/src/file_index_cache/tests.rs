use std::sync::Arc;

use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::access::AccessScope;
use crate::root::WorkspaceRoot;

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_000)
    }

    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("an absolute root")
}

fn scope_at(path: &str) -> AccessScope {
    AccessScope::primary_only(root(path))
}

fn entry(path: &str, kind: CandidateKind) -> IndexedPath {
    IndexedPath::new(path.to_owned(), kind)
}

#[test]
fn the_cache_round_trips_and_rejects_tampering() {
    futures_executor::block_on(async {
        let home = "/home/tester";
        let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new());
        let _environment = MapEnvironment::new().with("HOME", home);
        let scope = scope_at("/workspace");
        let entries = [
            entry("src/main.zig", CandidateKind::File),
            entry("docs", CandidateKind::Directory),
        ];

        assert!(load_from(files.as_ref(), home, &scope).await.is_none());
        save_to(files.as_ref(), home, &FixedClock, &scope, &entries)
            .await
            .expect("writable");
        let loaded = load_from(files.as_ref(), home, &scope).await.expect("present");
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries[0].path(), "src/main.zig");
        assert_eq!(loaded.entries[1].kind(), CandidateKind::Directory);

        let other = scope_at("/elsewhere");
        assert!(
            load_from(files.as_ref(), home, &other).await.is_none(),
            "a different scope must never reuse this file"
        );

        let path = cache_path(home, &root_strings(&scope));
        let mut bytes = files.read(&path).await.expect("readable");
        let flip = MAGIC.len() + SHA256_DIGEST_LEN + 4;
        bytes[flip] ^= 0xFF;
        files.write(&path, &bytes).await.expect("writable");
        assert!(
            load_from(files.as_ref(), home, &scope).await.is_none(),
            "bit flips break the digest and degrade to a rescan"
        );

        let evil = [entry("bad\x1bpath", CandidateKind::File)];
        save_to(files.as_ref(), home, &FixedClock, &scope, &evil)
            .await
            .expect("writable");
        let empty = load_from(files.as_ref(), home, &scope).await.expect("still valid");
        assert!(empty.entries.is_empty());

        save_to(files.as_ref(), home, &FixedClock, &scope, &[])
            .await
            .expect("writable");
        assert!(
            load_from(files.as_ref(), home, &scope).await.is_none(),
            "an empty scan deletes the persisted index rather than serving ghosts"
        );
    });
}
