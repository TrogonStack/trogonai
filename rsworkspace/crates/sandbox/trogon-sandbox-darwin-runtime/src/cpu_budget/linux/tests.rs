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
