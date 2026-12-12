use std::error::Error;
use std::fs;
use std::io::Write as _;
use std::process::{Command, Output, Stdio};
use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_wasm_machine::pack_raw_disk;

fn run(mut command: Command, bytes: &[u8]) -> Result<Output, Box<dyn Error>> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().ok_or("missing stdin")?.write_all(bytes)?;
    Ok(child.wait_with_output()?)
}

#[test]
#[ignore = "requires the compiled ARM64 core, tiled GPU firmware and a native Metal device"]
fn native_console_metal_tiled_dispatch_and_checkpoint() -> Result<(), Box<dyn Error>> {
    let core = SystemEnv.var("SANDBOX_ARM64_CORE")?;
    let firmware = SystemEnv.var("SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE")?;
    let temp = tempfile::tempdir()?;
    let raw = temp.path().join("disk.raw");
    let packed = temp.path().join("packed");
    let initrd = temp.path().join("initrd");
    let checkpoint = temp.path().join("idle.checkpoint");
    let busy_checkpoint = temp.path().join("busy.checkpoint");
    fs::write(&raw, [0u8; 8192])?;
    fs::write(&initrd, [0u8])?;
    let digest = hex::encode(pack_raw_disk(&raw, &packed, 4096)?);
    let console = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-console"));
        cmd.arg("--module")
            .arg(&core)
            .arg("--disk")
            .arg(packed.join("disk.json"))
            .args(["--disk-sha256", &digest, "--timeout-seconds", "45"]);
        cmd
    };
    let boot = |mut cmd: Command| {
        cmd.args(["boot", "--kernel"])
            .arg(&firmware)
            .arg("--initrd")
            .arg(&initrd)
            .args(["--memory-mib", "2"]);
        cmd
    };

    let mut cold = console();
    cold.args([
        "--metal",
        "--wait-for",
        "gpu active",
        "--expect",
        "gpu idle Z",
        "--save",
    ])
    .arg(&checkpoint);
    let output = run(boot(cold), b"g")?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let uart = std::str::from_utf8(&output.stdout)?;
    let scalar = uart.find("gpu add_bias 16\n").ok_or("missing guest scalar result")?;
    let tiled = uart
        .find("gpu multiply_matrices_tiled 4096\n")
        .ok_or("missing guest tiled result")?;
    let idle = uart.find("gpu idle Z").ok_or("missing guest idle state")?;
    assert!(scalar < tiled && tiled < idle, "{uart}");
    assert!(fs::metadata(&checkpoint)?.len() > 0);

    let mut restore = console();
    restore.args(["--metal", "--expect", "IAA", "restore"]).arg(&checkpoint);
    let output = run(restore, b"?a?")?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(std::str::from_utf8(&output.stdout)?.contains("IAA"));

    let mut cpu_only = console();
    cpu_only.args(["--expect", "!"]);
    let output = run(boot(cpu_only), b"")?;
    assert!(
        std::str::from_utf8(&output.stdout)?.contains('!'),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut busy = console();
    busy.args(["--metal", "--expect", "gpu active", "--save"])
        .arg(&busy_checkpoint);
    let output = run(boot(busy), b"")?;
    assert!(std::str::from_utf8(&output.stdout)?.contains("gpu active"));
    assert!(!output.status.success(), "saved a checkpoint with live GPU resources");
    assert_eq!(
        fs::metadata(busy_checkpoint).err().map(|error| error.kind()),
        Some(std::io::ErrorKind::NotFound)
    );
    Ok(())
}

#[test]
#[ignore = "requires the compiled Rust ARM64 core and assembled console firmware"]
fn native_console_cold_boot_and_checked_restore() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let core = SystemEnv.var_os("SANDBOX_ARM64_CORE").ok_or("missing core")?;
    let firmware = SystemEnv.var_os("SANDBOX_ARM64_FIRMWARE").ok_or("missing firmware")?;
    let raw = dir.path().join("disk.img");
    let initrd = dir.path().join("initrd");
    let packed = dir.path().join("packed");
    let checkpoint = dir.path().join("checkpoint");
    let mut disk = [0; 8192];
    disk[..4096].fill(b'D');
    fs::write(&raw, disk)?;
    fs::write(&initrd, [0])?;
    let digest = hex::encode(pack_raw_disk(&raw, &packed, 4096)?);
    let console = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-console"));
        cmd.arg("--module")
            .arg(&core)
            .arg("--disk")
            .arg(packed.join("disk.json"))
            .args(["--disk-sha256", &digest, "--timeout-seconds", "10"]);
        cmd
    };
    let mut boot = console();
    boot.args(["--wait-for", "A64 ready", "--expect", "AB", "--save"])
        .arg(&checkpoint)
        .args(["boot", "--kernel"])
        .arg(firmware)
        .arg("--initrd")
        .arg(initrd)
        .args(["--memory-mib", "2"]);
    let cold = run(boot, b"ab")?;
    assert!(cold.status.success(), "{}", String::from_utf8_lossy(&cold.stderr));
    assert_eq!(cold.stdout, b"A64 ready\nDAB");

    let mut restore = console();
    restore.args(["--expect", "XZ", "restore"]).arg(&checkpoint);
    let resumed = run(restore, b"xz")?;
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    assert_eq!(resumed.stdout, b"XZ");

    let mut corrupt = fs::read(&checkpoint)?;
    *corrupt.last_mut().ok_or("empty checkpoint")? ^= 1;
    fs::write(&checkpoint, corrupt)?;
    let mut invalid = console();
    invalid.args(["--expect", "XZ", "restore"]).arg(&checkpoint);
    let rejected = run(invalid, b"")?;
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    Ok(())
}
