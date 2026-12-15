use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use trogon_std::env::{ReadEnv, SystemEnv};

#[test]
fn lifetime_supervisor_child() -> Result<(), Box<dyn std::error::Error>> {
    let Some(directory) = SystemEnv.var_os("TROGON_SUPERVISOR_CHILD") else {
        return Ok(());
    };
    let (_lock, _commands) = super::supervise(std::path::Path::new(&directory))?;
    loop {
        std::thread::park();
    }
}

#[test]
fn eof_malformed_and_overlong_inputs_retire_the_host_within_a_bound() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    for (input, close_pipe) in [
        (Vec::new(), true),
        (b"not-json\n".to_vec(), false),
        (vec![b'x'; 4097], false),
        (
            b"{\"op\":\"snapshot\",\"id\":\"abc\",\"guest_synced\":true}\n".to_vec(),
            true,
        ),
        (
            b"{\"op\":\"snapshot\",\"id\":\"abc\",\"guest_synced\":true}\n".repeat(3),
            false,
        ),
    ] {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "lifetime_tests::lifetime_supervisor_child"])
            .env("TROGON_SUPERVISOR_CHILD", directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut pipe = child.stdin.take().ok_or("missing input pipe")?;
        pipe.write_all(&input)?;
        let pipe = if close_pipe {
            drop(pipe);
            None
        } else {
            Some(pipe)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait()? {
                assert!(status.success(), "supervisor did not retire cleanly: {status}");
                break;
            }
            if Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                return Err("supervisor retained the host past its retirement bound".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(pipe);
    }
    Ok(())
}

#[test]
fn template_preparation_excludes_lease_inputs_and_restore_requires_a_pin() {
    use clap::Parser as _;
    let parse = |extra: &[&str]| {
        super::Args::try_parse_from(
            [
                "machine",
                "--module",
                "core",
                "--kernel",
                "loader",
                "--initrd",
                "initrd",
                "--disk",
                "disk",
                "--disk-sha256",
                "digest",
            ]
            .into_iter()
            .chain(extra.iter().copied()),
        )
    };
    assert!(parse(&["--prepare-ram-template", "out"]).is_ok());
    for flag in ["--control-disk", "--state-dir", "--disk-snapshot", "--snapshot-dir"] {
        assert!(parse(&["--prepare-ram-template", "out", flag, "input"]).is_err());
    }
    assert!(parse(&["--doctor", "--ram-template", "input"]).is_err());
    assert!(parse(&["--doctor", "--ram-template-sha256", "digest"]).is_err());
    let mut restore = vec!["--doctor", "--ram-template", "input", "--ram-template-sha256", "digest"];
    assert!(parse(&restore).is_ok());
    restore.extend(["--disk-snapshot", "overlay"]);
    assert!(parse(&restore).is_err());
}
