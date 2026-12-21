use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

struct Sample {
    seconds: u64,
    ticks: u64,
    digest: String,
}

fn sample(machine: &mut Machine) -> Result<Sample, Box<dyn Error>> {
    machine.write_console(b"\r/usr/bin/clone-probe\r")?;
    let mut output = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(90);
    let budget = NonZeroU32::new(150_000).ok_or("missing step budget")?;
    while Instant::now() < deadline && output.len() < 65536 {
        let step = machine.step(budget)?;
        if matches!(step.disposition, MachineDisposition::Halted { .. }) {
            return Err("guest halted during RAM clone probe".into());
        }
        output.extend(step.console);
        for line in String::from_utf8_lossy(&output).split_terminator(['\n', '\r']) {
            let Some(fields) = line.strip_prefix("clone-probe ") else {
                continue;
            };
            let mut fields = fields.split_whitespace();
            let (Some(seconds), Some(ticks), Some(digest)) = (fields.next(), fields.next(), fields.next()) else {
                continue;
            };
            if digest.len() == 32 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Ok(Sample {
                    seconds: seconds.parse()?,
                    ticks: ticks.parse()?,
                    digest: digest.to_owned(),
                });
            }
        }
    }
    Err("missing RAM clone probe receipt".into())
}

pub(super) fn verify_pair(runtime: &Runtime, disk: &SparseDisk, parent: &mut Machine) -> TestResult {
    let before = sample(parent)?;
    let checkpoint = Zeroizing::new(parent.checkpoint()?);
    let mut previous = before.digest;
    for _ in 0..2 {
        let lower = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let mut child = runtime.restore_checkpoint(disk.clone(), &checkpoint)?;
        let after = sample(&mut child)?;
        let upper = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 5;
        if !(lower..=upper).contains(&after.seconds) || after.ticks <= before.ticks || after.digest == previous {
            return Err("RAM clone time or randomness check failed".into());
        }
        previous = after.digest;
        child.write_console(b"printf changed >/tmp/first-party-wasmtime-state && printf '%s%s\\n' clone written\r")?;
        await_receipt(&mut child, "\nclonewritten\n", |_| Ok(()))?;
    }
    parent.write_console(b"cksum /tmp/first-party-wasmtime-state\r")?;
    await_receipt(parent, "\n2747902096 16 /tmp/first-party-wasmtime-state\n", |_| Ok(()))?;
    eprintln!("RAM clone pair passed UTC, monotonic, entropy and parent isolation checks");
    Ok(())
}
