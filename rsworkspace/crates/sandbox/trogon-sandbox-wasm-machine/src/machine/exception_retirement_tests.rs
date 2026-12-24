use super::*;
#[cfg(feature = "exception-retirement-observation")]
use crate::ExceptionRetirementStatus;
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use crate::{BootEntropy, ColdBoot, Initrd};
use crate::{Compression, MachineLimits};
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use std::fs::{File, OpenOptions};
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use std::io::Write as _;
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use std::num::NonZeroU32;
use std::num::{NonZeroU64, NonZeroUsize};
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
use std::path::PathBuf;
#[cfg(feature = "exception-retirement-observation")]
use trogon_std::env::{ReadEnv as _, SystemEnv};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn synthetic_machine(export: &str) -> Result<Machine, Box<dyn std::error::Error>> {
    let source = format!(
        r#"(module
        (memory (export "memory") 1)
        (func (export "wasm_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "wasm_dealloc") (param i32 i32))
        (func (export "vm_configure_disk") (param i64 i32 i32 i32 i32) (result i32) i32.const 0)
        {export})"#
    );
    let runtime = Runtime::compile(
        &wat::parse_str(source)?,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(65536).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(5000).ok_or("fuel")?,
        },
    )?;
    Ok(Machine::instantiate(
        &runtime,
        SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::new())?,
    )?)
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_actual_wat_queries_exactly_twenty_two_words_and_restores_fuel() -> TestResult {
    let mut machine = synthetic_machine(
        r#"(global $calls (export "calls") (mut i32) (i32.const 0))
        (func (export "vm_exception_retirement_word") (param $version i32) (param $index i32) (result i64)
          local.get $version i32.const 1 i32.ne if unreachable end
          local.get $index global.get $calls i32.ne if unreachable end
          global.get $calls i32.const 1 i32.add global.set $calls
          local.get $index i32.eqz
          if (result i64) i64.const 1 else i64.const 0 end)"#,
    )?;
    machine.store.set_fuel(7)?;
    let observation = machine.exception_retirement_observation()?;
    assert_eq!(observation.status(), ExceptionRetirementStatus::Available);
    assert_eq!(observation.raw_words().map(|words| words[0]), Some(1));
    let calls = machine
        .instance
        .get_global(&mut machine.store, "calls")
        .ok_or("calls")?;
    assert_eq!(calls.get(&mut machine.store).i32(), Some(22));
    assert_eq!(machine.store.get_fuel()?, 7);
    assert!(!machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
fn counted_machine(header: i64, body: &str) -> Result<Machine, Box<dyn std::error::Error>> {
    let mut machine = synthetic_machine(&format!(
        r#"(global $calls (export "calls") (mut i32) (i32.const 0))
        (global (export "architectural") (mut i64) (i64.const 42))
        (func (export "vm_exception_retirement_word") (param $version i32) (param $index i32) (result i64)
          local.get $version i32.const 1 i32.ne if unreachable end
          local.get $index global.get $calls i32.ne if unreachable end
          global.get $calls i32.const 1 i32.add global.set $calls
          local.get $index i32.eqz
          if (result i64) i64.const {header} else {body} end)"#
    ))?;
    machine.memory.write(&mut machine.store, 4096, b"unchanged")?;
    Ok(machine)
}

#[cfg(feature = "exception-retirement-observation")]
fn query_count(machine: &mut Machine) -> Result<i32, Box<dyn std::error::Error>> {
    let calls = machine
        .instance
        .get_global(&mut machine.store, "calls")
        .ok_or("calls")?;
    calls
        .get(&mut machine.store)
        .i32()
        .ok_or_else(|| "call count type".into())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_refusal_headers_stop_after_one_query_and_restore_zero_fuel() -> TestResult {
    for (header, expected) in [
        ([1, 1, 0, 0, 0, 0, 0, 0], ExceptionRetirementStatus::NoMachine),
        ([1, 2, 0, 0, 0, 0, 0, 0], ExceptionRetirementStatus::UnsupportedVersion),
        ([1, 3, 0, 0, 0, 0, 0, 0], ExceptionRetirementStatus::InvalidIndex),
        ([2, 0, 0, 0, 0, 0, 0, 0], ExceptionRetirementStatus::UnsupportedVersion),
    ] {
        let mut machine = counted_machine(i64::from_le_bytes(header), "unreachable")?;
        machine.store.set_fuel(0)?;
        let observation = machine.exception_retirement_observation()?;
        assert_eq!(observation.status(), expected);
        assert!(observation.raw_words().is_none());
        assert_eq!(query_count(&mut machine)?, 1);
        assert_eq!(machine.store.get_fuel()?, 0);
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_malformed_headers_never_query_counter_words_or_poison() -> TestResult {
    for header in [
        [1, 4, 0, 0, 0, 0, 0, 0],
        [1, 0, 32, 0, 0, 0, 0, 0],
        [1, 0, 0, 9, 0, 0, 0, 0],
        [1, 0, 0, 1, 2, 0, 0, 0],
        [1, 0, 0, 0, 0, 1, 0, 0],
        [1, 0, 0, 0, 0, 0, 1, 0],
        [1, 0, 0, 0, 0, 0, 0, 1],
        [1, 0, 1, 1, 0, 0, 0, 0],
        [1, 1, 1, 0, 0, 0, 0, 0],
        [1, 2, 0, 1, 0, 0, 0, 0],
        [1, 3, 0, 0, 0, 1, 0, 0],
    ] {
        let mut machine = counted_machine(i64::from_le_bytes(header), "unreachable")?;
        machine.store.set_fuel(1)?;
        let observation = machine.exception_retirement_observation()?;
        assert_eq!(observation.status(), ExceptionRetirementStatus::Malformed);
        assert!(observation.raw_words().is_none());
        assert_eq!(query_count(&mut machine)?, 1);
        assert_eq!(machine.store.get_fuel()?, 1);
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_keeps_signed_high_bits_and_architectural_memory_and_global() -> TestResult {
    let body = r#"local.get $index i32.const 1 i32.eq
        local.get $index i32.const 5 i32.eq i32.or
        if (result i64) i64.const -9223372036854775808
        else
          local.get $index i32.const 13 i32.eq
          if (result i64) i64.const -1 else i64.const 0 end
        end"#;
    let mut machine = counted_machine(1, body)?;
    let before = machine.memory.data(&machine.store).to_vec();
    machine.store.set_fuel(0)?;
    let observation = machine.exception_retirement_observation()?;
    assert_eq!(observation.status(), ExceptionRetirementStatus::Available);
    let words = observation.raw_words().ok_or("available words")?;
    assert_eq!(words[1], i64::MIN);
    assert_eq!(words[5], i64::MIN);
    assert_eq!(words[13], -1);
    assert_eq!(query_count(&mut machine)?, 22);
    assert_eq!(machine.memory.data(&machine.store), before);
    let architectural = machine
        .instance
        .get_global(&mut machine.store, "architectural")
        .ok_or("architectural")?;
    assert_eq!(architectural.get(&mut machine.store).i64(), Some(42));
    assert_eq!(machine.store.get_fuel()?, 0);
    assert!(!machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_all_known_loss_bits_and_bounded_open_depth_are_header_valid() -> TestResult {
    for header in [[1, 0, 31, 0, 0, 0, 0, 0], [1, 0, 0, 8, 8, 0, 0, 0]] {
        let mut machine = counted_machine(i64::from_le_bytes(header), "i64.const 0")?;
        assert_eq!(
            machine.exception_retirement_observation()?.status(),
            ExceptionRetirementStatus::Available
        );
        assert_eq!(query_count(&mut machine)?, 22);
    }
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_traps_restore_prequery_fuel_and_poison_before_another_query() -> TestResult {
    let mut machine = counted_machine(1, "unreachable")?;
    machine.store.set_fuel(7)?;
    let error = machine.exception_retirement_observation().err().ok_or("trap")?;
    assert!(matches!(error, MachineError::ExceptionRetirementExecution));
    assert_eq!(error.to_string(), "exception retirement observation execution failed");
    assert_eq!(machine.store.get_fuel()?, 7);
    assert!(machine.poisoned);
    let before = query_count(&mut machine)?;
    assert!(matches!(
        machine.exception_retirement_observation(),
        Err(MachineError::ExceptionRetirementExecution)
    ));
    assert_eq!(query_count(&mut machine)?, before);
    assert_eq!(machine.store.get_fuel()?, 7);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_late_trap_discards_partial_words_and_restores_fuel() -> TestResult {
    let mut machine = counted_machine(1, "local.get $index i32.const 21 i32.eq if unreachable end i64.const 0")?;
    machine.store.set_fuel(11)?;
    assert!(matches!(
        machine.exception_retirement_observation(),
        Err(MachineError::ExceptionRetirementExecution)
    ));
    assert_eq!(query_count(&mut machine)?, 22);
    assert_eq!(machine.store.get_fuel()?, 11);
    assert!(machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_exhaustion_is_typed_and_restores_fuel_without_erasing_poison() -> TestResult {
    let mut machine = synthetic_machine(
        r#"(func (export "vm_exception_retirement_word") (param i32 i32) (result i64)
        (loop $again br $again) unreachable)"#,
    )?;
    machine.store.set_fuel(3)?;
    let error = machine
        .exception_retirement_observation()
        .err()
        .ok_or("fuel exhaustion")?;
    assert!(matches!(error, MachineError::ExceptionRetirementOutOfFuel));
    assert_eq!(error.to_string(), "exception retirement observation fuel exhausted");
    assert_eq!(machine.store.get_fuel()?, 3);
    assert!(machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_queries_share_one_budget_instead_of_resetting_each_word() -> TestResult {
    let mut machine = synthetic_machine(
        r#"(global $calls (export "calls") (mut i32) (i32.const 0))
        (func (export "vm_exception_retirement_word") (param i32) (param $index i32) (result i64)
        (local $left i32)
        global.get $calls i32.const 1 i32.add global.set $calls
        i32.const 300 local.set $left
        loop $again
          local.get $left i32.const 1 i32.sub local.tee $left br_if $again
        end
        local.get $index i32.eqz if (result i64) i64.const 1 else i64.const 0 end)"#,
    )?;
    machine.store.set_fuel(17)?;
    assert!(matches!(
        machine.exception_retirement_observation(),
        Err(MachineError::ExceptionRetirementOutOfFuel)
    ));
    let calls = query_count(&mut machine)?;
    assert!(calls > 1 && calls < 22);
    assert_eq!(machine.store.get_fuel()?, 17);
    assert!(machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
fn unmetered_machine(export: &str) -> Result<Machine, Box<dyn std::error::Error>> {
    let engine = wasmtime::Engine::default();
    let source = format!(r#"(module (memory (export "memory") 1){export})"#);
    let module = wasmtime::Module::from_binary(&engine, &wat::parse_str(source)?)?;
    let disk = SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::new())?;
    let mut store = Store::new(
        &engine,
        State {
            disk,
            limits: StoreLimitsBuilder::new().build(),
        },
    );
    let instance = Instance::new(&mut store, &module, &[])?;
    let memory = instance.get_memory(&mut store, "memory").ok_or("memory")?;
    Ok(Machine {
        instance,
        memory,
        store,
        stats: 0,
        fuel: 5000,
        memory_budget: 65536,
        runtime_digest: [0; 32],
        poisoned: false,
        metal: None,
    })
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_optional_resolution_never_calls_unavailable_fuel_or_getters() -> TestResult {
    for (export, status) in [
        ("", ExceptionRetirementStatus::MissingExport),
        (
            r#"(func (export "vm_exception_retirement_word") (param i32) (result i64) unreachable)"#,
            ExceptionRetirementStatus::WrongSignature,
        ),
        (
            r#"(export "vm_exception_retirement_word" (memory 0))"#,
            ExceptionRetirementStatus::WrongSignature,
        ),
    ] {
        let mut machine = unmetered_machine(export)?;
        assert!(machine.store.get_fuel().is_err());
        let observation = machine.exception_retirement_observation()?;
        assert_eq!(observation.status(), status);
        assert!(observation.raw_words().is_none());
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_unmetered_valid_getter_has_typed_fuel_error_before_query() -> TestResult {
    let mut machine = unmetered_machine(
        r#"(func (export "vm_exception_retirement_word") (param i32 i32) (result i64) unreachable)"#,
    )?;
    let error = machine.exception_retirement_observation().err().ok_or("unmetered")?;
    assert!(matches!(error, MachineError::ExceptionRetirementFuel));
    assert_eq!(
        error.to_string(),
        "exception retirement observation fuel control failed"
    );
    assert!(!machine.poisoned);
    Ok(())
}

#[test]
fn exception_retirement_unused_standard_console_path_never_queries_getter() -> TestResult {
    let mut machine = synthetic_machine(
        r#"(global (export "calls") (mut i32) (i32.const 0))
        (func (export "vm_push_console_input") (param i32 i32))
        (func (export "vm_exception_retirement_word") (param i32 i32) (result i64) unreachable)"#,
    )?;
    machine.write_console(b"safe")?;
    let calls = machine
        .instance
        .get_global(&mut machine.store, "calls")
        .ok_or("calls")?;
    assert_eq!(calls.get(&mut machine.store).i32(), Some(0));
    assert!(!machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_actual_wat_observes_temporary_cap_not_original_large_budget() -> TestResult {
    let mut config = wasmtime::Config::new();
    config.consume_fuel(true);
    let engine = wasmtime::Engine::new(&config)?;
    let source = r#"(module
      (import "test" "remaining" (func $remaining (result i64)))
      (memory (export "memory") 1)
      (global $seen (export "seen") (mut i64) (i64.const 0))
      (func (export "vm_exception_retirement_word") (param i32) (param $index i32) (result i64)
        local.get $index i32.eqz
        if (result i64)
          call $remaining global.set $seen i64.const 1
        else i64.const 0 end))"#;
    let module = wasmtime::Module::from_binary(&engine, &wat::parse_str(source)?)?;
    let disk = SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::new())?;
    let mut store = Store::new(
        &engine,
        State {
            disk,
            limits: StoreLimitsBuilder::new().build(),
        },
    );
    store.set_fuel(7)?;
    let remaining = wasmtime::Func::wrap(&mut store, |caller: Caller<'_, State>| {
        caller.get_fuel().map(|fuel| fuel as i64)
    });
    let instance = Instance::new(&mut store, &module, &[remaining.into()])?;
    let memory = instance.get_memory(&mut store, "memory").ok_or("memory")?;
    let mut machine = Machine {
        instance,
        memory,
        store,
        stats: 0,
        fuel: 2_000_000,
        memory_budget: 65536,
        runtime_digest: [0; 32],
        poisoned: false,
        metal: None,
    };
    assert_eq!(
        machine.exception_retirement_observation()?.status(),
        ExceptionRetirementStatus::Available
    );
    let seen = machine.instance.get_global(&mut machine.store, "seen").ok_or("seen")?;
    let seen = seen.get(&mut machine.store).i64().ok_or("seen type")?;
    assert!(seen > 0 && seen <= 1_000_000);
    assert_eq!(machine.store.get_fuel()?, 7);
    assert!(!machine.poisoned);
    Ok(())
}

#[cfg(feature = "exception-retirement-observation")]
#[test]
fn exception_retirement_configured_small_operation_budget_is_not_raised() -> TestResult {
    let mut machine = counted_machine(1, "i64.const 0")?;
    machine.fuel = 1;
    machine.store.set_fuel(7)?;
    assert!(matches!(
        machine.exception_retirement_observation(),
        Err(MachineError::ExceptionRetirementOutOfFuel)
    ));
    assert_eq!(machine.store.get_fuel()?, 7);
    assert!(machine.poisoned);
    Ok(())
}

#[cfg(all(
    feature = "exception-retirement-observation",
    any(target_os = "linux", target_vendor = "apple")
))]
#[test]
#[ignore = "requires root review, the pinned optional core, and an exclusive synthetic record destination"]
fn exception_retirement_actual_pinned_core_compatibility() -> TestResult {
    #[derive(serde::Serialize)]
    struct CompatibilityRecord {
        schema: &'static str,
        pid: u32,
        sequence: u8,
        status: &'static str,
        words: [String; 22],
    }

    fn observe(machine: &mut Machine, file: &mut File, sequence: u8, expected_retired: i64) -> TestResult {
        let before = machine.checkpoint()?;
        let mut stats_before = [0; 8];
        for (index, word) in stats_before.iter_mut().enumerate() {
            *word = machine.stat_word(index * 8)?;
        }
        machine.store.set_fuel(7)?;
        let observation = machine.exception_retirement_observation()?;
        assert_eq!(observation.status(), ExceptionRetirementStatus::Available);
        assert_eq!(machine.store.get_fuel()?, 7);
        assert!(!machine.poisoned);
        let mut stats_after = [0; 8];
        for (index, word) in stats_after.iter_mut().enumerate() {
            *word = machine.stat_word(index * 8)?;
        }
        assert!(stats_before == stats_after, "cached synthetic stats changed");
        let after = machine.checkpoint()?;
        assert!(before == after, "complete synthetic checkpoint changed");
        let raw = observation.raw_words().ok_or("available observation words")?;
        assert_eq!(raw[0], 1);
        assert_eq!(raw[1], expected_retired);
        assert_eq!(raw[5], expected_retired);
        for (index, word) in raw.iter().enumerate() {
            if !matches!(index, 0 | 1 | 5) {
                assert_eq!(*word, 0);
            }
        }
        let mut bytes = serde_json::to_vec(&CompatibilityRecord {
            schema: "standalone-exception-retirement-v1",
            pid: std::process::id(),
            sequence,
            status: "available",
            words: (*raw).map(|word| word.to_string()),
        })?;
        assert!(bytes.len() < 1024, "synthetic record exceeds its fixed bound");
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        file.flush()?;
        Ok(())
    }

    let module_path = PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_EXCEPTION_TEST_CORE")
            .ok_or("missing pinned optional core")?,
    );
    let output_path = PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_EXCEPTION_TEST_OUTPUT")
            .ok_or("missing exclusive synthetic output")?,
    );
    let module = crate::read_limited(&module_path, 8 << 20)?;
    assert_eq!(module.len(), 508206);
    assert_eq!(
        hex::encode(Sha256::digest(&module)),
        "b47c8c4a15b39d9bb53da722e0d76671c92d2e82aabd74786db804c58199aca6"
    );
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut file = options.open(output_path)?;
    let metadata = file.metadata()?;
    assert!(metadata.is_file() && metadata.len() == 0 && metadata.nlink() == 1);
    assert_eq!(metadata.mode() & 0o777, 0o600);

    let mut image = vec![0; 72];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image[64..68].copy_from_slice(&0xd503_201f_u32.to_le_bytes());
    image[68..72].copy_from_slice(&0x17ff_ffff_u32.to_le_bytes());
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(64 << 20).ok_or("synthetic host memory")?,
            fuel_per_operation: NonZeroU64::new(50_000_000_000).ok_or("synthetic fuel")?,
        },
    )?;
    let disk = SparseDisk::new(4096, 4096, Compression::Raw, BTreeMap::new())?;
    let mut machine = runtime.cold_boot(
        disk,
        ColdBoot {
            memory_mib: NonZeroU32::new(4).ok_or("synthetic guest memory")?,
            kernel: &image,
            initrd: Initrd::Raw(&[0]),
            arguments: "",
            entropy: BootEntropy::LinuxRngSeed,
        },
    )?;
    observe(&mut machine, &mut file, 1, 0)?;
    let batch = machine.step(NonZeroU32::new(1_000_000).ok_or("synthetic fixed steps")?)?;
    assert!(batch.console.is_empty(), "unexpected synthetic console output");
    assert_eq!(batch.disposition, MachineDisposition::Runnable);
    observe(&mut machine, &mut file, 2, 1_000_000)?;
    let metadata = file.metadata()?;
    assert!(metadata.len() <= 2 * 1024 && metadata.nlink() == 1);
    assert_eq!(metadata.mode() & 0o777, 0o600);
    Ok(())
}
