use super::*;
use crate::{BootObservation, Compression, MachineLimits};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::num::{NonZeroU64, NonZeroUsize};
use trogon_std::env::{ReadEnv, SystemEnv};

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

#[test]
fn boot_observation_optional_export_preserves_low_fuel_on_valid_and_malformed_return() -> TestResult {
    for bytes in [[1, 2, 2, 2, 0, 0, 0, 0], [2, 2, 2, 2, 0, 0, 0, 0]] {
        let word = i64::from_le_bytes(bytes);
        let mut machine = synthetic_machine(&format!(
            r#"(func (export "vm_boot_observation_v1") (result i64) i64.const {word})"#
        ))?;
        machine.store.set_fuel(1)?;
        let value = machine.boot_observation()?;
        assert_eq!(
            serde_json::to_value(value)?,
            serde_json::to_value(BootObservation::decode(word))?
        );
        assert_eq!(machine.store.get_fuel()?, 1);
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[test]
fn boot_observation_wrong_signature_is_a_safe_unavailable_category() -> TestResult {
    let mut machine =
        synthetic_machine(r#"(func (export "vm_boot_observation_v1") (param i32) (result i32) unreachable)"#)?;
    machine.store.set_fuel(0)?;
    assert_eq!(
        serde_json::to_value(machine.boot_observation()?)?["status"],
        "wrong_signature"
    );
    assert_eq!(machine.store.get_fuel()?, 0);
    assert!(!machine.poisoned);
    Ok(())
}

#[test]
fn boot_observation_genuine_trap_poison_is_fatal_and_fixed() -> TestResult {
    let mut machine = synthetic_machine(r#"(func (export "vm_boot_observation_v1") (result i64) unreachable)"#)?;
    let error = machine.boot_observation().err().ok_or("genuine trap must fail")?;
    assert!(matches!(error, MachineError::BootObservationExecution));
    assert_eq!(error.to_string(), "boot observation execution failed");
    assert!(machine.poisoned);
    assert!(matches!(
        machine.call::<_, i64>("vm_boot_observation_v1", ()),
        Err(MachineError::Poisoned)
    ));
    Ok(())
}

#[test]
fn boot_observation_missing_export_preserves_zero_remaining_fuel() -> TestResult {
    let mut machine = synthetic_machine("")?;
    machine.store.set_fuel(0)?;
    assert_eq!(
        serde_json::to_value(machine.boot_observation()?)?["status"],
        "missing_export"
    );
    assert_eq!(machine.store.get_fuel()?, 0);
    assert!(!machine.poisoned);
    Ok(())
}

#[test]
fn boot_observation_fuel_api_error_has_only_a_fixed_display() -> TestResult {
    let mut machine = unmetered_machine(r#"(func (export "vm_boot_observation_v1")(result i64)i64.const 0)"#)?;
    let error = machine.boot_observation().err().ok_or("fuel metering disabled")?;
    assert!(matches!(error, MachineError::BootObservationFuel));
    assert_eq!(error.to_string(), "boot observation fuel control failed");
    Ok(())
}

#[test]
#[ignore = "requires the pinned compiled first-party module and root synthetic fixture"]
fn boot_observation_actual_core_synthetic_state_and_fuel_are_unchanged() -> TestResult {
    let module = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_TEST_CORE")
            .ok_or("missing pinned core")?,
    )?;
    let fixture = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_TEST_FIXTURE")
            .ok_or("missing pinned synthetic fixture")?,
    )?;
    let snapshot = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_TEST_SNAPSHOT")
            .ok_or("missing pinned synthetic snapshot")?,
    )?;
    assert_eq!(
        hex::encode(Sha256::digest(&module)),
        "dd6471c99cfdc7be01bb35534048615077819750da378e9ba4900a43eb7acd97"
    );
    assert_eq!(
        hex::encode(Sha256::digest(&fixture)),
        "4c559a2879052d2f017e8e9b4cf05cd09f2973cdda3bab5b97a1cc2d967f0cc9"
    );
    assert_eq!(
        hex::encode(Sha256::digest(&snapshot)),
        "dd41743f58d14ab4718d65865cc2c4690cd6fdfe289f22860794a6a6f6a5fbd1"
    );
    let metadata: serde_json::Value = serde_json::from_slice(&fixture)?;
    assert_eq!(metadata["synthetic_only"], true);
    assert_eq!(metadata["real_guest"], false);
    let disk = SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::new())?;
    assert_eq!(
        hex::encode(disk.digest()),
        "5a58a45008fab21086d182263d95f25a46b77ae339b07466d334b556ab41dfb8"
    );
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(u32::MAX as usize).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(50_000_000_000).ok_or("fuel")?,
        },
    )?;
    let mut machine = runtime.restore_boot_snapshot(disk, &snapshot)?;
    let before = machine.checkpoint()?;
    machine.store.set_fuel(1)?;
    let observation = machine.boot_observation()?;
    assert_eq!(
        serde_json::to_value(observation)?,
        serde_json::to_value(BootObservation::decode(i64::from_le_bytes([1, 2, 2, 2, 0, 0, 0, 0])))?
    );
    assert_eq!(machine.store.get_fuel()?, 1);
    assert!(!machine.poisoned);
    let after = machine.checkpoint()?;
    assert!(before == after, "full synthetic state changed");
    println!("SYNTHETIC_OBSERVATION_STATE_FUEL_PASS");
    Ok(())
}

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

#[test]
fn boot_observation_optional_resolution_never_calls_unavailable_fuel_apis() -> TestResult {
    for (export, status) in [
        ("", "missing_export"),
        (
            r#"(func (export "vm_boot_observation_v1")(param i32)(result i32)unreachable)"#,
            "wrong_signature",
        ),
    ] {
        let mut machine = unmetered_machine(export)?;
        assert!(machine.store.get_fuel().is_err());
        assert_eq!(serde_json::to_value(machine.boot_observation()?)?["status"], status);
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[test]
fn v2_optional_export_is_preferred_with_v1_fallback_and_fuel_memory_identity() -> TestResult {
    let v1 = i64::from_le_bytes([1, 2, 2, 2, 0, 0, 0, 0]);
    let v2 = i64::from_le_bytes([2, 2, 2, 2, 0, 0, 3, 0]);
    for (exports, expected) in [
        (
            format!(
                r#"(func (export "vm_boot_observation_v2")(result i64)i64.const {v2})(func (export "vm_boot_observation_v1")(result i64)unreachable)"#
            ),
            BootObservation::decode_v2(v2),
        ),
        (
            format!(r#"(func (export "vm_boot_observation_v1")(result i64)i64.const {v1})"#),
            BootObservation::decode(v1),
        ),
    ] {
        let mut machine = synthetic_machine(&exports)?;
        let before = machine.memory.data(&machine.store).to_vec();
        machine.store.set_fuel(1)?;
        assert_eq!(machine.boot_observation()?, expected);
        assert_eq!(machine.store.get_fuel()?, 1);
        assert_eq!(machine.memory.data(&machine.store), before);
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[test]
fn v2_present_wrong_signature_or_invalid_payload_does_not_fallback() -> TestResult {
    let v1 = i64::from_le_bytes([1, 2, 2, 2, 0, 0, 0, 0]);
    for (export, status) in [
        (
            r#"(func (export "vm_boot_observation_v2")(param i32)(result i32)unreachable)"#.to_owned(),
            "wrong_signature",
        ),
        (
            format!(r#"(func (export "vm_boot_observation_v2")(result i64)i64.const {v1})"#),
            "invalid_version",
        ),
    ] {
        let mut machine = synthetic_machine(&format!(
            r#"{export}(func (export "vm_boot_observation_v1")(result i64)i64.const {v1})"#
        ))?;
        let before = machine.memory.data(&machine.store).to_vec();
        machine.store.set_fuel(1)?;
        assert_eq!(serde_json::to_value(machine.boot_observation()?)?["status"], status);
        assert_eq!(machine.store.get_fuel()?, 1);
        assert_eq!(machine.memory.data(&machine.store), before);
        assert!(!machine.poisoned);
    }
    Ok(())
}

#[test]
fn v2_optional_wrong_signature_returns_before_unmetered_fuel_apis() -> TestResult {
    let mut machine = unmetered_machine(
        r#"(func (export "vm_boot_observation_v2")(param i32)(result i32)unreachable)(func (export "vm_boot_observation_v1")(result i64)unreachable)"#,
    )?;
    assert!(machine.store.get_fuel().is_err());
    assert_eq!(
        serde_json::to_value(machine.boot_observation()?)?["status"],
        "wrong_signature"
    );
    assert!(!machine.poisoned);
    Ok(())
}

#[test]
#[ignore = "requires the pinned compiled first-party module and root synthetic fixture"]
fn boot_observation_v2_actual_core_synthetic_state_and_fuel_are_unchanged() -> TestResult {
    let module = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_V2_TEST_CORE")
            .ok_or("missing pinned core")?,
    )?;
    let fixture = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_V2_TEST_FIXTURE")
            .ok_or("missing pinned synthetic fixture")?,
    )?;
    let snapshot = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_V2_TEST_SNAPSHOT")
            .ok_or("missing pinned synthetic snapshot")?,
    )?;
    assert_eq!(
        hex::encode(Sha256::digest(&module)),
        "2d346e0de6b07cd1091fba5ed738612332add44bbca158d0b762b67a18f86bc7"
    );
    assert_eq!(
        hex::encode(Sha256::digest(&fixture)),
        "1e32df3b9dbf906298bc65dcae395ef50281f574bb14f6bd02e8d5c891ffe4e8"
    );
    assert_eq!(
        hex::encode(Sha256::digest(&snapshot)),
        "f66e9b7a85b4a0fa0766ea9624251afedf4765c552affddd91795d4e3b9e265d"
    );
    let metadata: serde_json::Value = serde_json::from_slice(&fixture)?;
    assert_eq!(metadata["synthetic_only"], true);
    assert_eq!(metadata["real_guest"], false);
    let disk = SparseDisk::new(8192, 4096, Compression::Raw, BTreeMap::new())?;
    assert_eq!(
        hex::encode(disk.digest()),
        "5a58a45008fab21086d182263d95f25a46b77ae339b07466d334b556ab41dfb8"
    );
    let runtime = Runtime::compile(
        &module,
        MachineLimits {
            memory_bytes: NonZeroUsize::new(u32::MAX as usize).ok_or("memory")?,
            fuel_per_operation: NonZeroU64::new(50_000_000_000).ok_or("fuel")?,
        },
    )?;
    let mut machine = runtime.restore_boot_snapshot(disk, &snapshot)?;
    let before = machine.checkpoint()?;
    machine.store.set_fuel(1)?;
    let observation = machine.boot_observation()?;
    assert_eq!(
        serde_json::to_value(observation)?,
        serde_json::to_value(BootObservation::decode_v2(i64::from_le_bytes([2, 2, 2, 2, 0, 0, 1, 0])))?
    );
    assert_eq!(machine.store.get_fuel()?, 1);
    assert!(!machine.poisoned);
    let after = machine.checkpoint()?;
    assert!(before == after, "full synthetic state changed");
    println!("SYNTHETIC_V2_OBSERVATION_STATE_FUEL_PASS");
    Ok(())
}
