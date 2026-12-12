use super::*;
use std::mem::MaybeUninit;

#[repr(C)]
struct Ratio {
    numerator: u32,
    denominator: u32,
}

#[link(name = "System")]
unsafe extern "C" {
    #[link_name = "mach_timebase_info"]
    fn mach_ratio(info: *mut Ratio) -> libc::c_int;
}

pub(super) struct Clock {
    pid: libc::pid_t,
    birth: u64,
    ratio: Ratio,
}

fn sample(pid: libc::pid_t) -> io::Result<libc::rusage_info_v0> {
    let mut usage = MaybeUninit::<libc::rusage_info_v0>::uninit();
    if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { usage.assume_init() })
}

impl Clock {
    pub(super) fn open(pid: u32) -> Result<Self> {
        let pid = libc::pid_t::try_from(pid)?;
        let birth = sample(pid)?.ri_proc_start_abstime;
        let mut ratio = Ratio {
            numerator: 0,
            denominator: 0,
        };
        ensure!(
            unsafe { mach_ratio(&mut ratio) } == 0 && ratio.numerator > 0 && ratio.denominator > 0,
            "independent Mach CPU ratio unavailable"
        );
        Ok(Self { pid, birth, ratio })
    }

    pub(super) fn read(&self) -> Result<Duration> {
        let usage = sample(self.pid)?;
        ensure!(
            usage.ri_proc_start_abstime == self.birth,
            "independent child birth changed"
        );
        let ticks = u128::from(usage.ri_user_time) + u128::from(usage.ri_system_time);
        let nanos = ticks * u128::from(self.ratio.numerator) / u128::from(self.ratio.denominator);
        Ok(Duration::from_nanos(u64::try_from(nanos)?))
    }
}
