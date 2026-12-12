use super::*;
use std::os::unix::fs::FileExt as _;

pub(super) struct Clock {
    stat: File,
    parent: u32,
    birth: u64,
    hz: u64,
}

impl Clock {
    pub(super) fn open(pid: u32) -> Result<Self> {
        let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })?;
        ensure!(hz > 0, "independent procfs CPU frequency unavailable");
        let mut clock = Self {
            stat: File::open(format!("/proc/{pid}/stat"))?,
            parent: std::process::id(),
            birth: 0,
            hz,
        };
        clock.birth = clock.fields()?.0;
        Ok(clock)
    }

    fn fields(&self) -> Result<(u64, u64)> {
        let mut bytes = [0; 4096];
        let count = self.stat.read_at(&mut bytes, 0)?;
        let end = bytes[..count]
            .iter()
            .rposition(|byte| *byte == b')')
            .context("independent procfs command absent")?;
        let fields: Vec<_> = std::str::from_utf8(&bytes[end + 1..count])?
            .split_ascii_whitespace()
            .collect();
        let value = |index: usize| -> Result<u64> {
            Ok(fields.get(index).context("independent procfs field absent")?.parse()?)
        };
        ensure!(value(1)? == u64::from(self.parent), "independent procfs parent changed");
        Ok((
            value(19)?,
            value(11)?
                .checked_add(value(12)?)
                .context("independent procfs CPU overflow")?,
        ))
    }

    pub(super) fn read(&self) -> Result<Duration> {
        let (birth, ticks) = self.fields()?;
        ensure!(birth == self.birth, "independent child birth changed");
        let nanos = u128::from(ticks % self.hz) * 1_000_000_000 / u128::from(self.hz);
        Ok(Duration::new(ticks / self.hz, u32::try_from(nanos)?))
    }
}
