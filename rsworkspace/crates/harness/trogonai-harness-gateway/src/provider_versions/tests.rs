use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

struct ScriptedFetcher {
    current: Version,
    failure: Mutex<Option<ProviderVersionError>>,
    fetches: AtomicUsize,
}

impl ScriptedFetcher {
    fn new(version: &str) -> Self {
        Self {
            current: parse_version(version).expect("a version"),
            failure: Mutex::new(None),
            fetches: AtomicUsize::new(0),
        }
    }

    fn fail_with(&self, error: ProviderVersionError) {
        *self.failure.lock().expect("no panicking test") = Some(error);
    }

    fn fetch_count(&self) -> usize {
        self.fetches.load(Ordering::Acquire)
    }
}

#[async_trait]
impl ProviderVersionFetcher for ScriptedFetcher {
    async fn fetch(&self, _provider: Provider) -> Result<Version, ProviderVersionError> {
        self.fetches.fetch_add(1, Ordering::AcqRel);
        if let Some(error) = *self.failure.lock().expect("no panicking test") {
            return Err(error);
        }
        Ok(self.current.clone())
    }
}

fn cache_only() -> PrivateStore {
    block_on(PrivateStore::new(MemoryPrivateDir::new()).child(&LeafName::new("versions").expect("leaf")))
        .expect("cache directory")
}

#[test]
fn bounded_stable_releases_are_accepted_and_header_or_url_data_is_rejected() {
    let version = parse_version(" v0.153.1\n").expect("a version");
    assert_eq!(version.as_str(), "0.153.1");
    for raw in [
        "",
        "latest",
        "1.2",
        "1.2.3.4",
        "1.2.3?x=y",
        "1.2.3\r\nHeader: value",
        "4294967296.1.2",
    ] {
        assert!(parse_version(raw).is_none(), "accepted {raw:?}");
    }
}

#[test]
fn the_cache_round_trips_and_rejects_damaged_data() {
    let dir = cache_only();
    assert!(block_on(read_cached(&dir, Provider::Codex)).is_err());
    let entry = CachedEntry {
        version: parse_version("0.153.1").expect("a version"),
        checked_at_ms: 500,
    };
    block_on(write_cached(&dir, Provider::Codex, &entry)).expect("written");
    let cached = block_on(read_cached(&dir, Provider::Codex)).expect("cached");
    assert_eq!(cached.version.as_str(), "0.153.1");
    assert!(cached.fresh(500));
    assert!(!cached.fresh(499));
    assert!(!cached.fresh(500 + REFRESH_INTERVAL.as_millis() as i64));
    block_on(dir.replace(
        &LeafName::new("codex.json").expect("leaf"),
        br#"{"version":"bad","checked_at_ms":0}"#,
    ))
    .expect("damaged");
    assert!(block_on(read_cached(&dir, Provider::Codex)).is_err());
}

#[test]
fn the_cache_is_created_from_a_fresh_home() {
    let store = PrivateStore::new(MemoryPrivateDir::new());
    let entry = CachedEntry {
        version: parse_version("1.0.13").expect("a version"),
        checked_at_ms: 500,
    };
    block_on(save_cached(&store, Provider::Grok, &entry)).expect("saved");
    let profile = block_on(store.child(&LeafName::new(Profile::DIR_NAME).expect("leaf"))).expect("profile");
    let cache = block_on(profile.child(&CACHE_DIR)).expect("cache");
    let cached = block_on(read_cached(&cache, Provider::Grok)).expect("cached");
    assert_eq!(cached.version.as_str(), "1.0.13");
}

#[test]
fn directories_symlinks_and_second_links_are_not_read_as_cache_files() {
    for provider in [Provider::Codex, Provider::Grok] {
        for kind in ["directory", "symlink", "hardlink"] {
            let dir = MemoryPrivateDir::new();
            dir.put_file(
                "target",
                br#"{"version":"1.2.3","checked_at_ms":500}"#,
                Mode::PRIVATE_FILE,
            );
            let name = cache_file(provider);
            let name = name.as_str();
            match kind {
                "directory" => {
                    dir.put_dir(name, Mode::PRIVATE_DIR);
                }
                "symlink" => dir.put_symlink(name),
                "hardlink" => dir.put_linked_file(
                    name,
                    br#"{"version":"1.2.3","checked_at_ms":500}"#,
                    Mode::PRIVATE_FILE,
                    2,
                ),
                _ => unreachable!(),
            }
            let store = PrivateStore::new(dir);
            assert!(block_on(read_cached(&store, provider)).is_err(), "{kind}");
        }
    }
}

#[test]
fn versions_refresh_automatically_and_the_last_valid_cache_survives_lookup_failure() {
    let mut fetcher = ScriptedFetcher::new("0.153.1");
    let tracer = Tracer::default();
    let home = PrivateStore::new(MemoryPrivateDir::new());

    block_on(resolve(Provider::Codex, &fetcher, Some(&home), 0, &tracer)).expect("first resolve");

    fetcher.current = parse_version("0.154.0").expect("a version");
    let version = block_on(resolve(
        Provider::Codex,
        &fetcher,
        Some(&home),
        REFRESH_INTERVAL.as_millis() as i64 - 1,
        &tracer,
    ))
    .expect("cached resolve");
    assert_eq!(version.as_str(), "0.153.1");
    assert_eq!(fetcher.fetch_count(), 1);

    let version = block_on(resolve(
        Provider::Codex,
        &fetcher,
        Some(&home),
        REFRESH_INTERVAL.as_millis() as i64,
        &tracer,
    ))
    .expect("refreshed");
    assert_eq!(version.as_str(), "0.154.0");

    fetcher.fail_with(ProviderVersionError::Unavailable);
    let version = block_on(resolve(
        Provider::Codex,
        &fetcher,
        Some(&home),
        2 * REFRESH_INTERVAL.as_millis() as i64,
        &tracer,
    ))
    .expect("fallback");
    assert_eq!(version.as_str(), "0.154.0");

    block_on(resolve(
        Provider::Codex,
        &fetcher,
        Some(&home),
        2 * REFRESH_INTERVAL.as_millis() as i64 + 1,
        &tracer,
    ))
    .expect("retried");
    assert_eq!(fetcher.fetch_count(), 3);
}

#[test]
fn failures_do_not_fabricate_a_version_or_suppress_cancellation() {
    let fetcher = ScriptedFetcher::new("0.153.1");
    fetcher.fail_with(ProviderVersionError::Unavailable);
    let tracer = Tracer::default();

    assert_eq!(
        block_on(resolve(Provider::Codex, &fetcher, None, 0, &tracer,)),
        Err(ProviderVersionError::Unavailable)
    );

    fetcher.failure.lock().expect("no panicking test").take();
    let home_dir = MemoryPrivateDir::new();
    home_dir.faults().fail_dir_sync();
    let home = PrivateStore::new(home_dir);
    let version = block_on(resolve(Provider::Codex, &fetcher, Some(&home), 0, &tracer)).expect("resolved");
    assert_eq!(version.as_str(), "0.153.1");
    assert!(block_on(cache_dir(&home)).expect("looked").is_none());

    let seeded_home = PrivateStore::new(MemoryPrivateDir::new());
    block_on(save_cached(
        &seeded_home,
        Provider::Codex,
        &CachedEntry {
            version: version.clone(),
            checked_at_ms: 0,
        },
    ))
    .expect("seeded");
    fetcher.fail_with(ProviderVersionError::Cancelled);
    assert_eq!(
        block_on(resolve(
            Provider::Codex,
            &fetcher,
            Some(&seeded_home),
            REFRESH_INTERVAL.as_millis() as i64,
            &tracer,
        )),
        Err(ProviderVersionError::Cancelled)
    );
}
