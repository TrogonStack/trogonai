use super::*;

#[test]
fn mirror_direct_alone_is_incompatible_with_leader_reads() {
    let cfg = Config {
        mirror_direct: true,
        ..Config::default()
    };
    assert!(require_leader_reads(&cfg).is_err());
}
