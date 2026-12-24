//! Export an HTTP capture after structural and deployment-specific redaction.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader};

use std::os::unix::fs::OpenOptionsExt as _;
use trogonai_harness_host_native::{ScrubPolicy, scrub_recording};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if !(2..=3).contains(&args.len()) {
        return Err("usage: scrub-http RAW.jsonl FIXTURE.jsonl [REDACTIONS.json]".into());
    }
    let mut policy = ScrubPolicy::default();
    if let Some(path) = args.get(2) {
        let literals: Vec<String> = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        for literal in literals {
            policy = policy.redact(literal);
        }
    }
    let mut scrubbed = Vec::new();
    scrub_recording(BufReader::new(File::open(&args[0])?), &mut scrubbed, &policy)?;
    trogonai_harness_host_native::ReplayHttpTransport::from_reader(io::Cursor::new(&scrubbed))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut output = options.open(&args[1])?;
    io::Write::write_all(&mut output, &scrubbed)?;
    output.sync_all()?;
    Ok(())
}
