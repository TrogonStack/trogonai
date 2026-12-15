use super::*;
use crate::{BootEntropy, ColdBoot, Compression, Initrd, MachineLimits};
use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::sync::Arc;

const CORE: &str = r#"(module
    (memory (export "memory") 1)
    (global $next (mut i32) (i32.const 1024))
    (func (export "wasm_alloc") (param $n i32) (result i32)
        global.get $next global.get $next local.get $n i32.add global.set $next)
    (func (export "wasm_dealloc") (param i32 i32))
    (func (export "vm_configure_disk") (param i64 i32 i32 i32 i32) (result i32) i32.const 0)
    (func (export "vm_cold_boot") (param i32 f64 i32 i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
        i32.const 64 local.get 10 i32.store
        i32.const 0)
)"#;

fn recorded_seed_len(entropy: BootEntropy) -> Result<u32, Box<dyn std::error::Error>> {
    let runtime = Runtime::compile(
        &wat::parse_str(CORE)?,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(8 << 20).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(1_000_000).ok_or("fuel")?,
        },
    )?;
    let disk = SparseDisk::new(
        8192,
        4096,
        Compression::Raw,
        BTreeMap::from([(0, Arc::from([0_u8; 8]))]),
    )?;
    let machine = runtime.cold_boot(
        disk,
        ColdBoot {
            memory_mib: NonZeroU32::new(2).ok_or("RAM")?,
            kernel: &[0],
            initrd: Initrd::Raw(&[0]),
            arguments: "",
            entropy,
        },
    )?;
    Ok(u32::from_le_bytes(
        machine.view(64, 4)?.try_into().map_err(|_| "seed length")?,
    ))
}

#[test]
fn linux_native_and_module_boots_keep_the_thirty_two_byte_seed() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(BootEntropy::LinuxRngSeed.seed_len(), 32);
    assert_eq!(recorded_seed_len(BootEntropy::LinuxRngSeed)?, 32);
    Ok(())
}

#[test]
fn darwin_managed_boots_draw_the_additive_xnu_seed() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(BootEntropy::DarwinXnuRandomSeed.seed_len(), 288);
    assert_eq!(recorded_seed_len(BootEntropy::DarwinXnuRandomSeed)?, 288);
    Ok(())
}

#[test]
fn darwin_restore_requires_a_fresh_host_handoff_and_a_capable_core() -> Result<(), Box<dyn std::error::Error>> {
    let limits = || -> Result<MachineLimits, Box<dyn std::error::Error>> {
        Ok(MachineLimits {
            memory_bytes: NonZeroUsize::new(8 << 20).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(1_000_000).ok_or("fuel")?,
        })
    };
    let disk = SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::new())?;
    let legacy = CORE.replace(
        "(func (export \"vm_cold_boot\")",
        r#"(func (export "vm_restore_snapshot") (param i32 i32) (result i32) i32.const 0)
           (func (export "vm_cold_boot")"#,
    );
    let old = Runtime::compile(&wat::parse_str(&legacy)?, limits()?)?;
    old.restore_boot_snapshot(disk.clone(), b"TRGARM24")?;
    assert!(matches!(
        old.restore_boot_snapshot(disk.clone(), b"TRGARM25"),
        Err(MachineError::CheckpointFormat)
    ));
    assert!(old.restore_boot_snapshot(disk.clone(), b"TRGARM26").is_err());

    let current = legacy.replace(
        "(func (export \"vm_cold_boot\")",
        r#"(func (export "vm_restore_clone") (param i32 i32 i64 i32 i32) (result i32)
            i32.const 64 local.get 2 i64.store
            local.get 4 i32.const 32 i32.ne
            local.get 3 i64.load local.get 3 i64.load offset=8 i64.or
            local.get 3 i64.load offset=16 i64.or local.get 3 i64.load offset=24 i64.or
            i64.eqz i32.or)
           (func (export "vm_cold_boot")"#,
    );
    let runtime = Runtime::compile(&wat::parse_str(current)?, limits()?)?;
    let before = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros();
    let machine = runtime.restore_boot_snapshot(disk, b"TRGARM26")?;
    let after = SystemTime::now().duration_since(UNIX_EPOCH)?.as_micros();
    let epoch = u64::from_le_bytes(machine.view(64, 8)?.try_into()?);
    assert!((before..=after).contains(&u128::from(epoch)));
    Ok(())
}
