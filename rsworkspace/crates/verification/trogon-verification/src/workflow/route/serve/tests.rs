use super::*;
fn pin(expiry: u64) -> Pin {
    Pin {
        project: "project".into(),
        incarnation: "incarnation".into(),
        position: 58,
        generation: 1,
        artifact: "component".into(),
        deployment: "deployment".into(),
        expires_at: expiry,
    }
}
#[test]
fn installing_a_renewal_keeps_the_previous_reader_consistent() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let file = directory.path().join("route.json");
    install(&file, b"original")?;
    let mut previous = fs::File::open(&file)?;
    install(&file, b"renewal")?;
    assert_eq!(std::io::read_to_string(&mut previous)?, "original");
    assert_eq!(fs::read(file)?, b"renewal");
    Ok(())
}

#[test]
fn overlap_never_extends_a_request_or_changes_its_target() {
    assert!(pin(80).permits(pin(60), 59));
    assert!(!pin(80).permits(pin(60), 60));
    assert!(!pin(80).permits(pin(81), 59));
    assert!(!pin(80).permits(
        Pin {
            generation: 2,
            ..pin(60)
        },
        59
    ));
    assert!(!pin(80).permits(
        Pin {
            project: "other".into(),
            ..pin(60)
        },
        59
    ));
}
