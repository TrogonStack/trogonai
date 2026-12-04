use super::*;
#[test]
fn mach_cpu_delta_agrees_with_the_posix_process_clock() -> io::Result<()> {
    fn posix_cpu() -> Duration {
        let mut value = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut value) },
            0
        );
        Duration::new(value.tv_sec as u64, value.tv_nsec as u32)
    }
    let clock = ProcessClock::open(std::process::id())?;
    let start = clock.read()?;
    let reference = posix_cpu();
    while posix_cpu() - reference < Duration::from_millis(150) {
        std::hint::spin_loop();
    }
    let elapsed = posix_cpu() - reference;
    assert!((clock.read()? - start).abs_diff(elapsed) < Duration::from_millis(30));
    Ok(())
}
