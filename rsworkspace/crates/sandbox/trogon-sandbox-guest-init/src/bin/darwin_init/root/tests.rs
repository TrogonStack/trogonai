use super::*;

#[test]
fn rejects_host_filesystems_before_network_configuration() {
    for name in [b"apfs".as_slice(), b"hfs", b"ext4fs", b"ext4-extra", b""] {
        let name: Vec<_> = name.iter().map(|value| *value as libc::c_char).collect();
        assert_eq!(
            classify(&name, 0).err().map(|error| error.kind()),
            Some(io::ErrorKind::Unsupported)
        );
    }
}

#[test]
fn distinguishes_readonly_and_writable_exact_guest_filesystem() {
    let name = [b'e' as _, b'x' as _, b't' as _, b'4' as _, 0];
    assert!(matches!(
        classify(&name, (libc::MNT_ROOTFS | libc::MNT_RDONLY) as u32),
        Ok(RootMode::ReadOnly)
    ));
    assert!(classify(&name, 0).is_err());
    assert!(matches!(
        classify(&name, libc::MNT_ROOTFS as u32),
        Ok(RootMode::Writable)
    ));
    assert!(matches!(
        classify(&name, (libc::MNT_ROOTFS | libc::MNT_NOSUID) as u32),
        Ok(RootMode::Writable)
    ));
}
