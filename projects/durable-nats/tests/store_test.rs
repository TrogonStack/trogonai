//! Store correctness tests: KV key encoding and round-trip properties.

use durable_nats::store::kv_key;
use durable_nats::stream::DEBUG_KEY;

#[test]
fn kv_key_is_safe_and_stable() {
    let long = "x".repeat(4095);
    let cases: &[&str] = &["", "default", "some/origin", "a.b.c", "über", long.as_str()];
    for origin in cases {
        let k = kv_key(origin);
        assert!(
            !k.chars().any(|c| matches!(c, '=' | ' ' | '\t' | '\n')),
            "invalid KV key for {origin:?}: {k:?}"
        );
        assert_ne!(
            k, DEBUG_KEY,
            "collision with DebugKey for origin {origin:?}"
        );
        assert_eq!(kv_key(origin), k, "kvKey not stable for {origin:?}");
    }
}
