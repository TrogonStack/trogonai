use super::*;

#[test]
fn opaque_ids_reject_unbounded_or_control_input() {
    assert_eq!(OpaqueId::new("checkout-1").unwrap().as_str(), "checkout-1");
    assert_eq!(OpaqueId::new("é".repeat(64)).unwrap().as_str().len(), 128);
    for value in ["", " leading", "trailing ", &"a".repeat(129), "bad\nid"] {
        assert!(OpaqueId::new(value).is_err());
    }
}
