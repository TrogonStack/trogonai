use std::{io, mem::MaybeUninit, time::Duration};

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

#[link(name = "System")]
unsafe extern "C" {
    #[link_name = "mach_timebase_info"]
    fn read_timebase(info: *mut Timebase) -> libc::c_int;
}

pub(super) struct ProcessClock {
    pid: libc::pid_t,
    start_time: u64,
    timebase: Timebase,
}

impl ProcessClock {
    pub(super) fn open(pid: u32) -> io::Result<Self> {
        let pid = libc::pid_t::try_from(pid).map_err(io::Error::other)?;
        let sample = rusage(pid)?;
        let mut timebase = Timebase { numer: 0, denom: 0 };
        // The kernel fills this fixed-size public structure.
        if unsafe { read_timebase(&mut timebase) } != 0 || timebase.numer == 0 || timebase.denom == 0 {
            return Err(io::Error::other("Mach clock frequency unavailable"));
        }
        Ok(Self {
            pid,
            start_time: sample.ri_proc_start_abstime,
            timebase,
        })
    }

    pub(super) fn read(&self) -> io::Result<Duration> {
        let sample = rusage(self.pid)?;
        if sample.ri_proc_start_abstime != self.start_time {
            return Err(io::Error::other("original engine process exited"));
        }
        let ticks = u128::from(sample.ri_user_time) + u128::from(sample.ri_system_time);
        let nanos = ticks * u128::from(self.timebase.numer) / u128::from(self.timebase.denom);
        Ok(Duration::from_nanos(u64::try_from(nanos).map_err(io::Error::other)?))
    }
}

fn rusage(pid: libc::pid_t) -> io::Result<libc::rusage_info_v0> {
    let mut sample = MaybeUninit::<libc::rusage_info_v0>::uninit();
    // RUSAGE_INFO_V0 determines the exact writable buffer type for this interface.
    if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, sample.as_mut_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { sample.assume_init() })
}

#[cfg(test)]
mod tests {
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
}
