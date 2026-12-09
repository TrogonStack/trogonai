#![allow(clippy::unwrap_used)]
//! Canonical transport record bounds and identity checks.

use trogonai_harness_subagent::{communication_store, control_store, create_store};
use trogonai_harness_types::SessionId;

#[test]
fn reservation_transport_roundtrips_and_rejects_another_root() {
    let root = SessionId::new("root").unwrap();
    let other = SessionId::new("other").unwrap();
    let record = create_store::Record::new(root.clone());
    let bytes = record.render();
    let decoded = create_store::decode_transport(bytes.as_bytes(), &root).unwrap();
    assert_eq!(decoded, record);
    assert!(matches!(
        create_store::decode_transport(bytes.as_bytes(), &other),
        Err(create_store::LoadError::Invalid)
    ));
}

#[test]
fn transport_records_reject_oversized_input_before_decoding() {
    let root = SessionId::new("root").unwrap();
    let bytes = vec![b' '; 8 * 1024 * 1024 + 1];
    assert!(matches!(
        create_store::decode_transport(&bytes, &root),
        Err(create_store::LoadError::TooLarge)
    ));
    assert_eq!(
        control_store::decode_transport(&bytes, &root),
        Err(control_store::LoadError::TooLarge)
    );
    assert!(matches!(
        communication_store::decode_transport(&bytes, &root),
        Err(communication_store::LoadError::TooLarge)
    ));
}

#[test]
fn malformed_transport_records_are_never_absent() {
    let root = SessionId::new("root").unwrap();
    for bytes in [b"null".as_slice(), b"{}", b"", b"[]"] {
        assert!(matches!(
            create_store::decode_transport(bytes, &root),
            Err(create_store::LoadError::Invalid)
        ));
        assert_eq!(
            control_store::decode_transport(bytes, &root),
            Err(control_store::LoadError::Invalid)
        );
        assert!(matches!(
            communication_store::decode_transport(bytes, &root),
            Err(communication_store::LoadError::Invalid)
        ));
    }
}
