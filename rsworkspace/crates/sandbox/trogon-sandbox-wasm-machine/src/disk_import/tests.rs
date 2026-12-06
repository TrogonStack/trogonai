use super::*;

#[test]
fn competing_imports_publish_one_complete_directory() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("raw");
    let output = temp.path().join("packed");
    fs::write(&input, [7; 8192])?;
    let barrier = std::sync::Barrier::new(2);
    let run = || {
        barrier.wait();
        pack_raw_disk(&input, &output, 4096)
    };
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(run);
        let second = run();
        (first.join(), second)
    });
    let results = [
        first.map_err(|_| io::Error::other("disk import thread panicked"))?,
        second,
    ];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .any(|r| matches!(r, Err(DiskImportError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists))
    );
    assert!(output.join("disk.json").is_file());
    assert!(output.join("chunks/0.bin").is_file());
    assert!(output.join("chunks/1.bin").is_file());
    assert_eq!(fs::read_dir(temp.path())?.count(), 2);
    Ok(())
}
