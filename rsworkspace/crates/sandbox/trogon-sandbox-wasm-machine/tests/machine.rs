use std::collections::BTreeMap;
use std::error::Error;
use std::io::Write as _;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use trogon_sandbox_wasm_machine::{BootEntropy, ColdBoot, Initrd};
use trogon_std::env::{ReadEnv, SystemEnv};

use trogon_sandbox_wasm_machine::{Compression, MachineDisposition, MachineError, MachineLimits, Runtime, SparseDisk};

const CORE: &str = r#"(module
    (import "env" "host_fetch_disk_chunk" (func $fetch (param i32 i32 i32) (result i32)))
    (memory (export "memory") 1)
    (global $next (mut i32) (i32.const 1024))
    (func (export "wasm_alloc") (param $n i32) (result i32)
        global.get $next global.get $next local.get $n i32.add global.set $next)
    (func (export "wasm_dealloc") (param i32 i32))
    (func (export "vm_configure_disk") (param i64 i32 i32 i32 i32) (result i32)
        i32.const 0 i32.const 100 i32.const 8 call $fetch i32.const 1 i32.ne)
    (func (export "vm_restore_snapshot") (param i32 i32) (result i32)
        i32.const 98 local.get 0 i32.load8_u i32.store8 i32.const 0)
    (func (export "vm_push_console_input") (param i32 i32)
        i32.const 98 local.get 0 i32.load8_u i32.store8)
    (func (export "vm_step_batch") (param i32) (result i32)
        local.get 0 i32.const 42 i32.eq
        if (loop $burn br $burn) end i32.const 1)
    (func (export "vm_stats") (param i32)
        local.get 0 i64.const 1 i64.store offset=16)
    (func (export "vm_drain_console") (result i32) i32.const 3)
    (func (export "vm_console_ptr") (result i32) i32.const 98)
    (func (export "vm_save_snapshot") (param i32) (result i32) i32.const 0)
    (func (export "vm_snapshot_ptr") (result i32) i32.const 98)
    (func (export "vm_snapshot_len") (result i32) i32.const 1)
    (func (export "vm_snapshot_clear"))
)"#;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
#[ignore = "requires the compiled Rust ARM64 core and assembled console firmware"]
fn independent_arm64_firmware_runs_and_forks_on_wasmtime() -> TestResult {
    let module = std::fs::read(SystemEnv.var_os("SANDBOX_ARM64_CORE").ok_or("missing core")?)?;
    let firmware = std::fs::read(SystemEnv.var_os("SANDBOX_ARM64_FIRMWARE").ok_or("missing firmware")?)?;
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&[b'D'; 4096])?;
    let image = SparseDisk::new(
        8192,
        4096,
        Compression::Deflate,
        BTreeMap::from([(0, Arc::from(encoder.finish()?))]),
    )?;
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(32 << 20).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(100_000_000).ok_or("fuel")?,
        },
    )?;
    let mut first = runtime.cold_boot(
        image.clone(),
        ColdBoot {
            memory_mib: NonZeroU32::new(2).ok_or("RAM")?,
            kernel: &firmware,
            initrd: Initrd::Raw(&[0]),
            arguments: "",
            entropy: BootEntropy::LinuxRngSeed,
        },
    )?;
    let budget = NonZeroU32::new(1024).ok_or("step budget")?;
    let result = first.step(budget)?;
    assert_eq!(result.console, b"A64 ready\nD");
    assert_eq!(result.disposition, MachineDisposition::Idle);
    let checkpoint = first.checkpoint()?;
    let mut fork = runtime.restore_checkpoint(image, &checkpoint)?;
    first.write_console(b"ab")?;
    fork.write_console(b"xz")?;
    assert_eq!(first.step(budget)?.console, b"AB");
    assert_eq!(fork.step(budget)?.console, b"XZ");
    Ok(())
}

fn disk(byte: u8) -> Result<SparseDisk, MachineError> {
    SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::from([(0, Arc::from([byte]))]))
}

fn runtime(wat: &str) -> Result<Runtime, Box<dyn Error>> {
    let bytes = wat::parse_str(wat)?;
    Ok(Runtime::compile(
        &bytes,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(65536).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(5_000).ok_or("fuel")?,
        },
    )?)
}

#[test]
fn disk_fetch_uart_and_checkpoint_restore_have_independent_state() -> TestResult {
    let portable_disk = SparseDisk::new(
        8192,
        4096,
        Compression::Deflate,
        BTreeMap::from([(0, Arc::from(*b"a")), (1, Arc::from(*b"b"))]),
    )?;
    assert_eq!(
        hex::encode(portable_disk.digest()),
        "6a7a318a11592ab815f85c57d86f0668e49413da61226f99c5e6e466116732a9"
    );
    let host = runtime(CORE)?;
    let mut first = host.restore_boot_snapshot(disk(b'D')?, b"A")?;
    assert!(first.verify_managed_abi().is_err());
    let step = NonZeroU32::MIN;
    let batch = first.step(step)?;
    assert_eq!(batch.disposition, MachineDisposition::Idle);
    assert_eq!(batch.console, [b'A', 0, b'D']);
    first.write_console(b"X")?;
    let checkpoint = first.checkpoint()?;
    let mut fork = host.restore_checkpoint(disk(b'D')?, &checkpoint)?;
    assert_eq!(fork.step(step)?.console, [b'X', 0, b'D']);
    fork.write_console(b"F")?;
    assert_eq!(first.step(step)?.console, [b'X', 0, b'D']);
    assert!(matches!(
        host.restore_checkpoint(disk(b'E')?, &checkpoint),
        Err(MachineError::CheckpointIdentity)
    ));
    let mut corrupt = checkpoint;
    *corrupt.last_mut().ok_or("empty checkpoint")? ^= 1;
    assert!(matches!(
        host.restore_checkpoint(disk(b'D')?, &corrupt),
        Err(MachineError::CheckpointIntegrity)
    ));
    Ok(())
}

#[test]
fn halt_keeps_full_width_counters_and_an_optional_instruction() -> TestResult {
    let halt = CORE.replace(
        "local.get 0 i64.const 1 i64.store offset=16",
        "local.get 0 i64.const 0xffff000000000044 i64.store
         local.get 0 i64.const 9007199254740993 i64.store offset=8
         local.get 0 i64.const 2 i64.store offset=16
         local.get 0 i64.const 1 i64.store offset=24",
    );
    for opcode in [None, Some(0xffff_ffff_u32)] {
        let module = if let Some(op) = opcode {
            halt.replacen(
                "(memory",
                &format!(r#"(func (export "vm_fault_instruction") (result i64) i64.const {op}) (memory"#),
                1,
            )
        } else {
            halt.clone()
        };
        let host = runtime(&module)?;
        let mut machine = host.restore_boot_snapshot(disk(b'D')?, b"H")?;
        let batch = machine.step(NonZeroU32::MIN)?;
        assert_eq!(batch.disposition, MachineDisposition::Halted { reason: 2 });
        assert_eq!(batch.console, [b'H', 0, b'D']);
        let location = machine.execution_location()?;
        assert_eq!(location.program_counter, 0xffff_0000_0000_0044);
        assert_eq!(location.instructions, 9_007_199_254_740_993);
        assert_eq!(location.instruction, opcode);
    }
    Ok(())
}

#[test]
fn infinite_guest_work_traps_and_disables_reuse() -> TestResult {
    let host = runtime(CORE)?;
    let mut machine = host.restore_boot_snapshot(disk(1)?, b"A")?;
    assert!(matches!(
        machine.step(NonZeroU32::new(42).ok_or("steps")?),
        Err(MachineError::Wasm(_))
    ));
    assert!(matches!(machine.step(NonZeroU32::MIN), Err(MachineError::Poisoned)));
    Ok(())
}

#[test]
fn guest_cannot_return_console_outside_linear_memory() -> TestResult {
    let truncated = CORE.replace(
        r#"(export "vm_console_ptr") (result i32) i32.const 98"#,
        r#"(export "vm_console_ptr") (result i32) i32.const 65535"#,
    );
    let mut machine = runtime(&truncated)?.restore_boot_snapshot(disk(1)?, b"A")?;
    assert!(matches!(
        machine.step(NonZeroU32::MIN),
        Err(MachineError::InvalidBuffer)
    ));
    Ok(())
}

#[test]
#[ignore = "requires the compiled Rust ARM64 core and freestanding HTTP guest"]
fn arm64_guest_uses_virtio_ethernet_for_a_wisp_http_exchange() -> TestResult {
    let module = std::fs::read(SystemEnv.var_os("SANDBOX_ARM64_CORE").ok_or("missing core")?)?;
    let guest = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_ARM64_NETWORK_FIRMWARE")
            .ok_or("missing HTTP guest")?,
    )?;
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(48 << 20).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(100_000_000).ok_or("fuel")?,
        },
    )?;
    let mut machine = runtime.cold_boot(
        disk(1)?,
        ColdBoot {
            memory_mib: NonZeroU32::new(2).ok_or("guest memory")?,
            kernel: &guest,
            initrd: Initrd::Raw(&[0]),
            arguments: "",
            entropy: BootEntropy::LinuxRngSeed,
        },
    )?;
    machine.verify_managed_abi()?;
    machine.enable_network()?;
    machine.send_frame(&[3, 0, 0, 0, 0, 1, 0, 0, 0])?;
    let mut request = Vec::new();
    let mut console = Vec::new();
    let mut connected = false;
    for tick in 0..100 {
        machine.poll_network(f64::from(tick * 20))?;
        let step = machine.step(NonZeroU32::new(8192).ok_or("step")?)?;
        console.extend(step.console);
        while let Some(frame) = machine.receive_frame()? {
            match frame.as_slice() {
                [1, 1, 0, 0, 0, 1, 0x90, 0x1f, host @ ..] => {
                    assert!(!connected);
                    assert_eq!(host, b"10.0.2.2");
                    connected = true;
                }
                [2, 1, 0, 0, 0, body @ ..] => {
                    assert!(connected);
                    request.extend_from_slice(body);
                    machine.send_frame(&[3, 1, 0, 0, 0, 1, 0, 0, 0])?;
                    if request.ends_with(b"\r\n\r\n") {
                        assert_eq!(
                            request,
                            b"GET /fixture HTTP/1.1\r\nHost: 10.0.2.2:8080\r\nConnection: close\r\n\r\n"
                        );
                        let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nnet-proof-ok";
                        assert!(machine.receive_room(1)?.is_some_and(|n| n >= reply.len()));
                        machine.send_frame(&[&[2u8, 1, 0, 0, 0][..], reply].concat())?;
                        machine.send_frame(&[4, 1, 0, 0, 0, 2])?;
                    }
                }
                [4, 1, 0, 0, 0, _] => {}
                _ => return Err("unexpected relay packet".into()),
            }
        }
        if console.ends_with(b"\n") {
            break;
        }
    }
    assert!(!request.is_empty());
    assert_eq!(String::from_utf8(console)?, "HTTP guest received net-proof-ok\n");
    Ok(())
}

#[test]
fn cold_disk_api_uses_distinct_envelope_and_rejects_old_core() -> TestResult {
    let old = runtime(CORE)?;
    let mut old_machine = old.restore_boot_snapshot(disk(b'D')?, b"A")?;
    assert!(!old_machine.supports_disk_checkpoints());
    assert!(matches!(
        old_machine.disk_checkpoint(),
        Err(MachineError::CheckpointFormat)
    ));

    let core = CORE
        .replace(
            "(func (export \"vm_snapshot_ptr\") (result i32) i32.const 98)",
            "(func (export \"vm_snapshot_ptr\") (result i32) i32.const 200 i64.const 0x31304b5344475254 i64.store i32.const 208 i64.const 16 i64.store i32.const 200)",
        )
        .replace(
            "(func (export \"vm_snapshot_len\") (result i32) i32.const 1)",
            "(func (export \"vm_snapshot_len\") (result i32) i32.const 20)",
        )
        .replacen(
            "(memory",
            r#"(func (export "vm_restore_disk_snapshot") (param i32 i32) (result i32)
                local.get 1 i32.const 20 i32.ne)
            (memory"#,
            1,
        );
    let host = runtime(&core)?;
    let mut source = host.restore_boot_snapshot(disk(b'D')?, b"A")?;
    assert!(source.supports_disk_checkpoints());
    let checkpoint = source.disk_checkpoint()?;
    assert!(checkpoint.starts_with(b"TRGVD001"));
    let mut fresh = host.restore_boot_snapshot(disk(b'D')?, b"fresh")?;
    fresh.restore_disk_checkpoint(&checkpoint)?;
    let mut wrong_base = host.restore_boot_snapshot(disk(b'E')?, b"fresh")?;
    assert!(matches!(
        wrong_base.restore_disk_checkpoint(&checkpoint),
        Err(MachineError::CheckpointIdentity)
    ));
    assert!(matches!(
        host.restore_checkpoint(disk(b'D')?, &checkpoint),
        Err(MachineError::CheckpointFormat)
    ));
    Ok(())
}

#[test]
#[ignore = "requires a freshly compiled core and virtio-block.S built with COLD_DISK_RESTORE; synthetic firmware only"]
fn actual_wasm_cold_disk_restore_preserves_writes_and_fork_isolation() -> TestResult {
    let module = std::fs::read(SystemEnv.var_os("SANDBOX_ARM64_CORE").ok_or("missing core")?)?;
    let firmware = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_ARM64_COLD_DISK_FIRMWARE")
            .ok_or("missing cold disk firmware")?,
    )?;
    let disk = SparseDisk::new(
        8192,
        4096,
        Compression::Raw,
        BTreeMap::from([(0, Arc::from([b'D'; 4096]))]),
    )?;
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(64 << 20).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(500_000_000).ok_or("fuel")?,
        },
    )?;
    let memory_mib = NonZeroU32::new(2).ok_or("RAM")?;
    let boot = || ColdBoot {
        memory_mib,
        kernel: &firmware,
        initrd: Initrd::Raw(&[0]),
        arguments: "",
        entropy: BootEntropy::LinuxRngSeed,
    };
    let step = NonZeroU32::new(4096).ok_or("step budget")?;
    let mut parent = runtime.cold_boot(disk.clone(), boot())?;
    assert!(parent.supports_disk_checkpoints());
    assert_eq!(parent.step(step)?.console, b"A64 ready\nD");
    let retained = parent.disk_checkpoint()?;
    assert_eq!(retained.len(), 104 + 20 + 8 + 512);
    parent.write_console(b"a")?;
    assert_eq!(parent.step(step)?.console, b"A");
    let mut fork = runtime.cold_boot(disk.clone(), boot())?;
    fork.restore_disk_checkpoint(&retained)?;
    assert_eq!(fork.step(step)?.console, b"A64 ready\nD");
    fork.write_console(b"?")?;
    assert_eq!(fork.step(step)?.console, b"V");
    fork.write_console(b"b")?;
    assert_eq!(fork.step(step)?.console, b"B");
    parent.write_console(b"?")?;
    assert_eq!(parent.step(step)?.console, b"A");
    let before = fork.disk_checkpoint()?;
    let mut corrupt = retained.clone();
    *corrupt.last_mut().ok_or("empty checkpoint")? ^= 1;
    assert!(matches!(
        fork.restore_disk_checkpoint(&corrupt),
        Err(MachineError::CheckpointIntegrity)
    ));
    assert_eq!(fork.disk_checkpoint()?, before);
    assert!(
        fork.restore_disk_checkpoint(&retained).is_err(),
        "applied disk sectors after CPU execution"
    );
    let mut second = runtime.cold_boot(disk, boot())?;
    second.restore_disk_checkpoint(&retained)?;
    assert_eq!(second.step(step)?.console, b"A64 ready\nD");
    second.write_console(b"?=")?;
    assert_eq!(second.step(step)?.console, b"VD");
    Ok(())
}
