use std::fs;

use tempfile::TempDir;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn digest_of(bytes: &[u8]) -> Digest {
    Digest::from_sha256(Sha256::digest(bytes).into())
}

fn folder(sums: &str) -> Result<TempDir, std::io::Error> {
    let folder = tempfile::tempdir()?;
    fs::write(folder.path().join(KERNEL_FILE), b"kernel")?;
    fs::write(folder.path().join(IMAGE_FILE), b"image")?;
    fs::write(folder.path().join(SUMS_FILE), sums)?;
    Ok(folder)
}

#[test]
fn the_pinned_sums_name_both_files() -> TestResult {
    let (kernel, image) = (digest_of(b"kernel"), digest_of(b"image"));
    let sums = format!(
        "{}  other\n{}  smp.wasm\n{} *alpine.erofs\n",
        "0".repeat(64),
        kernel.hex(),
        image.hex()
    );
    let folder = folder(&sums)?;
    let set = load(folder.path(), &digest_of(sums.as_bytes()))?;
    assert_eq!((set.kernel_sha256(), set.image_sha256()), (kernel.hex(), image.hex()));
    set.verify()?;
    Ok(())
}

#[test]
fn sums_the_operator_did_not_pin_are_refused() -> TestResult {
    let sums = format!("{}  smp.wasm\n{}  alpine.erofs\n", "0".repeat(64), "0".repeat(64));
    let folder = folder(&sums)?;
    let loaded = load(folder.path(), &digest_of(b"others"));
    assert!(matches!(loaded, Err(KernelsError::Digest { .. })), "{loaded:?}");
    Ok(())
}

#[test]
fn pinned_sums_without_a_file_are_refused() -> TestResult {
    let sums = format!("{}  smp.wasm\n{}  alpine.erofs.old\n", "0".repeat(64), "0".repeat(64));
    let folder = folder(&sums)?;
    let loaded = load(folder.path(), &digest_of(sums.as_bytes()));
    assert!(matches!(loaded, Err(KernelsError::NotListed(IMAGE_FILE))), "{loaded:?}");
    Ok(())
}
