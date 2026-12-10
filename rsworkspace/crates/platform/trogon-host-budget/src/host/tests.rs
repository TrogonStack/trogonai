use std::os::fd::AsRawFd as _;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt as _;

#[test]
fn reads_psi_some_avg10() {
    let text = "some avg10=12.50 avg60=3.00 avg300=1.00 total=1\nfull avg10=1.00 avg60=0 avg300=0 total=1\n";
    assert_eq!(super::parse_psi_some_avg10(text), Some(12.5));
}

/// Fifty processes that share one program's pages hold little memory of their own; their
/// summed RSS counts the shared pages fifty times.
#[cfg(target_os = "linux")]
#[test]
fn shared_pages_do_not_count_once_per_process() {
    let spawn = |group: i32| {
        std::process::Command::new("sleep")
            .arg("30")
            .process_group(group)
            .spawn()
            .unwrap()
    };
    let first = spawn(0);
    let pgid = first.id();
    let mut children: Vec<_> = (1..50).map(|_| spawn(pgid as i32)).collect();
    children.push(first);
    // A child still running the forked test binary holds that binary's memory.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !children
        .iter()
        .all(|c| std::fs::read_to_string(format!("/proc/{}/comm", c.id())).is_ok_and(|n| n.trim() == "sleep"))
    {
        assert!(std::time::Instant::now() < deadline, "the children did not exec sleep");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mb = super::ProcessTable::snapshot(&[pgid]).group_mb(pgid);
    super::kill_group(pgid, libc::SIGKILL);
    for mut c in children {
        c.wait().unwrap();
    }
    assert!(mb < 20, "50 sleeps counted as {mb} MB");
}

/// A build maps the libraries it reads (rustc maps every rlib). Those pages are file
/// cache the OS can drop, not memory the process holds, though RSS counts them.
#[test]
fn file_pages_a_process_maps_are_not_its_memory() {
    const LEN: usize = 200 << 20;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rlib");
    std::fs::write(&path, vec![1u8; LEN]).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let me = std::process::id();
    let before = super::process_mb(me);
    // SAFETY: a private read-only mapping of a file this test owns, unmapped below.
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            LEN,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(map, libc::MAP_FAILED);
    // SAFETY: the mapping is LEN readable bytes.
    let pages = unsafe { std::slice::from_raw_parts(map.cast::<u8>(), LEN) };
    std::hint::black_box(pages.iter().step_by(4096).map(|b| u64::from(*b)).sum::<u64>());
    let mapped = super::process_mb(me);
    // SAFETY: `map` is the mapping made above, no longer borrowed.
    unsafe { libc::munmap(map, LEN) };
    let grew = mapped.saturating_sub(before);
    assert!(
        grew < 50,
        "200 MB of mapped file counted as {grew} MB of the process's memory"
    );
}
