use super::*;
use trogon_decider_runtime::StreamPosition;

fn snapshot(position: u64, size: usize) -> EncodedSnapshot {
    EncodedSnapshot::new("test", StreamPosition::try_new(position).unwrap(), vec![255; size])
}

#[test]
fn oversized_snapshot_survives_a_fresh_load() -> std::io::Result<()> {
    let cache = Overflow::default();
    let reader = cache.clone();
    for size in [KV_LIMIT, KV_LIMIT + 1] {
        let large = snapshot(128, size);
        let key = format!("read.v1.{size}.issues");
        assert!(cache.stage(&key, 7, large.clone())?.is_none());
        assert!(reader.get(&key, 7).as_deref() == Some(&large));
        assert!(reader.get(&key, 8).is_none());
        assert!(reader.get("read.v1.other.issues", 7).is_none());
    }
    Ok(())
}

#[test]
fn small_snapshot_keeps_its_wire_format() -> std::io::Result<()> {
    let cache = Overflow::default();
    let small = snapshot(64, 10);
    assert_eq!(cache.stage("key", 0, small.clone())?, Some(small.into_bytes().unwrap()));
    assert!(cache.get("key", 0).is_none());
    Ok(())
}

#[test]
fn eviction_and_delayed_writes_respect_revision_and_position() {
    let cache = Overflow::default();
    cache.insert("a", 0, snapshot(128, 100), 180);
    cache.insert("a", 0, snapshot(64, 100), 180);
    assert_eq!(cache.get("a", 0).unwrap().position.as_u64(), 128);
    cache.insert("a", 1, snapshot(64, 100), 180);
    cache.insert("a", 0, snapshot(256, 100), 180);
    assert_eq!(cache.get("a", 1).unwrap().position.as_u64(), 64);
    cache.insert("b", 0, snapshot(64, 100), 180);
    assert!(cache.get("a", 1).is_none());
    assert!(cache.get("b", 0).is_some());
    cache.insert("c", 0, snapshot(64, 181), 180);
    assert!(cache.get("c", 0).is_none());
    assert!(cache.get("b", 0).is_some());
}
