#![cfg(not(feature = "native-storage"))]

use std::{path::Path, process::Command};

#[test]
fn default_build_refuses_opt_in_storage_keys_explicitly() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/atlas-native-origin");
    let output = Command::new(env!("CARGO_BIN_EXE_trogon-atlas-inspect"))
        .arg("--bundle")
        .arg(fixture.join("bundle.json"))
        .arg("--trusted-key")
        .arg(fixture.join("issuer.pem"))
        .arg("--check-storage-keys")
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"Atlas inspection failed: native-storage-feature-unavailable\n"
    );
    Ok(())
}
