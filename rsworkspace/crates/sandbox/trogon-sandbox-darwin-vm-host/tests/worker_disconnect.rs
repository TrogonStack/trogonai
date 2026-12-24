use std::io;
use std::process::{Command, Stdio};

#[test]
fn closed_worker_event_pipe_exits_cleanly() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let result = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-vm-host"))
        .arg("--doctor")
        .stdout(Stdio::from(writer))
        .status()?;
    assert!(result.success());
    Ok(())
}
