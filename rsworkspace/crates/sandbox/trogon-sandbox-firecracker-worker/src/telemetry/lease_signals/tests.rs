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
