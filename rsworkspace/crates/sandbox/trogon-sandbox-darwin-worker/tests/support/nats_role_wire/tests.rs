#[test]
fn protected_probe_list_covers_actual_credential_audit_event() {
    assert!(super::protected_subjects().contains(&"sandbox.audit.credentials.event"));
}

#[test]
fn io_causes_preserve_kind_and_os_code_without_private_payloads() -> anyhow::Result<()> {
    const PRIVATE: &str = "synthetic-private-wire-payload";
    for kind in [std::io::ErrorKind::ConnectionRefused, std::io::ErrorKind::TimedOut] {
        for constructor in [
            super::ProbeIoError::Connect,
            super::ProbeIoError::Read,
            super::ProbeIoError::Write,
            super::ProbeIoError::Payload,
        ] {
            let error = constructor(std::io::Error::new(kind, PRIVATE).into());
            let source = std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<super::ProbeIoSourceError>())
                .ok_or_else(|| anyhow::anyhow!("typed probe source missing"))?;
            assert_eq!(source.kind, kind);
            assert_eq!(source.os_code, None);
            for text in [
                format!("{error}"),
                format!("{error:?}"),
                format!("{source}"),
                format!("{source:?}"),
            ] {
                assert!(!text.contains(PRIVATE));
            }
            assert!(std::error::Error::source(source).is_none());
        }
    }
    let original = std::io::Error::from_raw_os_error(61);
    let expected_kind = original.kind();
    let error = super::ProbeIoError::Connect(original.into());
    let source = std::error::Error::source(&error)
        .and_then(|source| source.downcast_ref::<super::ProbeIoSourceError>())
        .ok_or_else(|| anyhow::anyhow!("typed probe source missing"))?;
    assert_eq!(source.kind, expected_kind);
    assert_eq!(source.os_code, Some(61));
    Ok(())
}
