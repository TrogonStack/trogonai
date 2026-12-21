use super::*;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn fallback_preserves_relative_links_and_executable_mode() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("template");
    let destination = fixture.path().join("slot");
    std::fs::create_dir(&source)?;
    std::fs::write(source.join("entry"), b"workspace fixture")?;
    std::fs::set_permissions(source.join("entry"), std::fs::Permissions::from_mode(0o755))?;
    symlink("entry", source.join("link"))?;
    copy_tree(&source, &destination)?;
    assert_eq!(std::fs::read_link(destination.join("link"))?, Path::new("entry"));
    assert_eq!(
        std::fs::metadata(destination.join("entry"))?.permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(std::fs::read(destination.join("entry"))?, b"workspace fixture");
    assert!(matches!(
        copy_tree(&source, &destination),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists
    ));
    let alias = fixture.path().join("alias");
    symlink(&source, &alias)?;
    assert!(copy_tree(&alias, &fixture.path().join("unexpected")).is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn sparse_fallback_preserves_data_and_holes() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = File::create_new(fixture.path().join("source"))?;
    let len = 32 * 1024 * 1024;
    let data_at = len / 2;
    source.set_len(len)?;
    source.write_all_at(b"slot", data_at)?;
    drop(source);
    let source = File::open(fixture.path().join("source"))?;
    let output = File::create_new(fixture.path().join("destination"))?;
    copy_sparse(&source, &output, len)?;
    drop(output);
    let output = File::open(fixture.path().join("destination"))?;
    let mut value = [0; 4];
    output.read_exact_at(&mut value, data_at)?;
    assert_eq!(&value, b"slot");
    output.read_exact_at(&mut value, len - 4)?;
    assert_eq!(value, [0; 4]);
    let metadata = output.metadata()?;
    assert_eq!(metadata.len(), len);
    assert!(metadata.blocks() * 512 < len / 2);
    Ok(())
}
