use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Writes a lease's VMM cgroup under `root`, the way the jailer lays it out.
fn lease(root: &Path, name: &str) -> Result<(), std::io::Error> {
    let vm = root.join(name).join("vm");
    std::fs::create_dir_all(&vm)?;
    std::fs::write(vm.join("cpu.stat"), "usage_usec 1\n")
}

#[test]
fn an_error_while_listing_children_fails_the_whole_listing() -> TestResult {
    let root = tempfile::tempdir()?;
    lease(root.path(), "lease-a")?;
    let children = vec![
        Ok((std::ffi::OsString::from("lease-a"), root.path().join("lease-a"))),
        Err(std::io::Error::other("entry vanished mid-listing")),
    ];
    assert!(leases_in(children.into_iter()).is_err());
    let complete = vec![Ok((std::ffi::OsString::from("lease-a"), root.path().join("lease-a")))];
    assert_eq!(
        leases_in(complete.into_iter())?,
        vec![("lease-a".to_owned(), root.path().join("lease-a").join("vm"))]
    );
    Ok(())
}

#[test]
fn a_cgroup_recreated_under_the_same_name_reads_as_another_cgroup() -> TestResult {
    let root = tempfile::tempdir()?;
    let aside = tempfile::tempdir()?;
    lease(root.path(), "lease-a")?;
    let signals = LeaseSignals::new(root.path().to_path_buf(), LeaseTelemetry::Cgroup)?.ok_or("telemetry is on")?;
    let first = signals.read()?;
    assert_eq!(signals.read()?, first, "an unchanged cgroup keeps its id");

    // Moved rather than deleted, so the filesystem cannot hand its inode to the new one.
    std::fs::rename(root.path().join("lease-a"), aside.path().join("lease-a"))?;
    lease(root.path(), "lease-a")?;
    let second = signals.read()?;
    assert_eq!((first.len(), second.len()), (1, 1));
    assert_eq!(first[0].lease, second[0].lease);
    assert_ne!(first[0].cgroup, second[0].cgroup);
    Ok(())
}
