use std::collections::BTreeMap;
use std::error::Error;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_wasm_machine::{Compression, MachineError, MachineLimits, Runtime, SparseDisk};

#[test]
#[ignore = "invoked by the Chromium checkpoint exchange fixture"]
fn exchange_browser_checkpoint() -> Result<(), Box<dyn Error>> {
    let module = std::fs::read(SystemEnv.var_os("SANDBOX_ARM64_CORE").ok_or("missing module")?)?;
    let input = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_CHECKPOINT_IN")
            .ok_or("missing browser checkpoint")?,
    )?;
    let output = SystemEnv
        .var_os("SANDBOX_CHECKPOINT_OUT")
        .ok_or("missing return path")?;
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(32 << 20).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(100_000_000).ok_or("fuel")?,
        },
    )?;
    let disk = |byte: u8| {
        SparseDisk::new(
            8192,
            4096,
            Compression::Raw,
            BTreeMap::from([(0, Arc::from([byte; 4096]))]),
        )
    };
    assert!(matches!(
        runtime.restore_checkpoint(disk(b'E')?, &input),
        Err(MachineError::CheckpointIdentity)
    ));
    let mut guest = runtime.restore_checkpoint(disk(b'D')?, &input)?;
    guest.write_console(b"managed")?;
    assert_eq!(guest.step(NonZeroU32::new(4096).ok_or("steps")?)?.console, b"MANAGED");
    guest.write_console(b"resumed")?;
    std::fs::write(output, guest.checkpoint()?)?;
    Ok(())
}
