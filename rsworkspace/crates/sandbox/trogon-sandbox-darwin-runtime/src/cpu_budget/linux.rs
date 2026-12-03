use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::time::Duration;

pub(super) struct ProcessClock {
    stat: File,
    parent: u32,
    ticks_per_second: u64,
}

impl ProcessClock {
    pub(super) fn open(pid: u32, parent: u32, ticks_per_second: u64) -> io::Result<Self> {
        if ticks_per_second == 0 {
            return Err(io::Error::other("invalid kernel clock frequency"));
        }
        // An open procfs descriptor continues to name the original task when its PID is reused.
        let clock = Self {
            stat: File::open(format!("/proc/{pid}/stat"))?,
            parent,
            ticks_per_second,
        };
        clock.read()?;
        Ok(clock)
    }

    pub(super) fn read(&self) -> io::Result<Duration> {
        let mut bytes = [0; 4096];
        let n = self.stat.read_at(&mut bytes, 0)?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid engine procfs stat");
        // comm can contain arbitrary bytes, including spaces and parentheses.
        let end_comm = bytes[..n].iter().rposition(|&b| b == b')').ok_or_else(invalid)?;
        let tail = &bytes[end_comm + 1..n];
        let mut fields = std::str::from_utf8(tail)
            .map_err(|_| invalid())?
            .split_ascii_whitespace();
        // proc_pid_stat(5) puts ppid, utime and stime at fields 4, 14 and 15. This tail starts at field 3.
        let owner: u32 = fields.nth(1).ok_or_else(invalid)?.parse().map_err(|_| invalid())?;
        if owner != self.parent {
            return Err(io::Error::other("engine is no longer owned by this supervisor"));
        }
        let user: u64 = fields.nth(9).ok_or_else(invalid)?.parse().map_err(|_| invalid())?;
        let sys: u64 = fields.next().ok_or_else(invalid)?.parse().map_err(|_| invalid())?;
        let ticks = user.checked_add(sys).ok_or_else(invalid)?;
        let hz = self.ticks_per_second;
        let nanos = u128::from(ticks % hz) * 1_000_000_000 / u128::from(hz);
        Ok(Duration::new(ticks / hz, nanos as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    struct OwnedChild(Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn accounts_only_the_owned_engine_and_rejects_a_reaped_process() -> Result<(), Box<dyn std::error::Error>> {
        let mut busy = OwnedChild(Command::new("yes").stdout(Stdio::null()).spawn()?);
        let idle = OwnedChild(Command::new("sleep").arg("30").spawn()?);
        let parent = std::process::id();
        let ticks = Command::new("getconf").arg("CLK_TCK").output()?;
        let hz = std::str::from_utf8(&ticks.stdout)?.trim().parse()?;
        let busy_clock = ProcessClock::open(busy.0.id(), parent, hz)?;
        let idle_clock = ProcessClock::open(idle.0.id(), parent, hz)?;
        let baseline = busy_clock.read()?;
        let idle_at_start = idle_clock.read()?;
        let until = Instant::now() + Duration::from_secs(5);
        while busy_clock.read()? - baseline < Duration::from_millis(150) {
            assert!(Instant::now() < until, "busy engine did not accumulate CPU");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(idle_clock.read()? - idle_at_start < Duration::from_millis(100));
        assert!(ProcessClock::open(busy.0.id(), idle.0.id(), hz).is_err());
        busy.0.kill()?;
        busy.0.wait()?;
        assert!(busy_clock.read().is_err());
        Ok(())
    }
}
