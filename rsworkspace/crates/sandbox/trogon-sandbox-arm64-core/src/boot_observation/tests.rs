use super::*;
use crate::{Fault, processor_mode::Mode};
use std::collections::BTreeMap;
use std::io::Write;
use trogon_std::env::{ReadEnv, SystemEnv};

const THREAD: u64 = 0xffff_fe00_1000_0000;
const THREAD_RO: u64 = THREAD + 0x10000;
const PROC: u64 = THREAD + 0x20000;
const KERNPROC: u64 = THREAD + 0x30000;
const TASK: u64 = THREAD + 0x40000;
const METADATA: u64 = THREAD + 0x50000;
const VNODE: u64 = 0xffff_fe00_2000_0000;
const MOUNT: u64 = VNODE + 0x10000;
const ROOT_GLOBAL: u64 = 0xffff_fe00_0797_5818;
const RO: u64 = 1 << 7;
const NX: u64 = (1 << 53) | (1 << 54);

struct Fixture {
    machine: Machine,
    next: u64,
    root: u64,
    leaves: BTreeMap<u64, u64>,
}

impl Fixture {
    fn new() -> Result<Self, Fault> {
        let mut image = vec![0; 68];
        image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
        image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
        image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
        image[56..60].copy_from_slice(b"ARM\x64");
        image[64..68].copy_from_slice(&0xd503_201f_u32.to_le_bytes());
        let mut machine = Machine::boot(&image, 2)?;
        let root = machine.base + 0x1000;
        machine.cpu.sctlr = 1;
        machine.cpu.translation.tcr = (16 << 16) | (2 << 30);
        machine.cpu.translation.ttbr[1] = root;
        machine.cpu.translation.mair = 0xff;
        machine.cpu.mode = Mode::KernelHandler;
        machine.cpu.tpidr_el1 = THREAD;
        let mut f = Self {
            machine,
            next: root + 0x1000,
            root,
            leaves: BTreeMap::new(),
        };
        for guard in OWNER_GUARDS.iter().chain(ROOT_GUARDS) {
            f.write(guard.address, guard.bytes, RO)?;
        }
        f.number(THREAD + 0x410, THREAD_RO, 8, NX)?;
        f.number(THREAD_RO, THREAD, 8, RO | NX)?;
        f.number(THREAD_RO + 0x18, PROC, 8, RO | NX)?;
        f.number(THREAD_RO + 0x28, TASK, 8, RO | NX)?;
        f.number(0xffff_fe00_071a_83d0, KERNPROC, 8, RO | NX)?;
        f.number(0xffff_fe00_070f_f800, KERNPROC, 8, RO | NX)?;
        f.number(0xffff_fe00_0710_0d20, 0x40000, 4, RO | NX)?;
        f.number(0xffff_fe00_0710_0ce8, METADATA, 8, RO | NX)?;
        f.number(0xffff_fe00_0710_0c88, THREAD_RO, 8, RO | NX)?;
        f.number(0xffff_fe00_0710_0c90, THREAD_RO + 0x4000, 8, RO | NX)?;
        f.number(0xffff_fe00_0710_0c38, PROC, 8, RO | NX)?;
        f.number(0xffff_fe00_0710_0c40, KERNPROC + 0x1000, 8, RO | NX)?;
        f.number(0xffff_fe00_0798_9df0, 0x1000, 8, NX)?;
        f.number(PROC + 0x60, 1, 4, NX)?;
        f.number(METADATA + ((THREAD_RO >> 10) & 0x0000_000f_ffff_fff0), 3, 2, NX)?;
        f.number(METADATA + ((PROC >> 10) & 0x0000_000f_ffff_fff0), 25, 2, NX)?;
        f.number(METADATA + ((KERNPROC >> 10) & 0x0000_000f_ffff_fff0), 25, 2, NX)?;
        f.number(ROOT_GLOBAL, VNODE, 8, NX)?;
        f.number(VNODE + 0x54, 1, 4, NX)?;
        f.number(VNODE + 0x71, 2, 1, NX)?;
        f.number(VNODE + 0xd8, MOUNT, 8, NX)?;
        f.number(MOUNT + 0x70, 0x4001, 4, NX)?;
        Ok(f)
    }

    fn allocate(&mut self) -> u64 {
        let result = self.next;
        self.next += 4096;
        result
    }

    fn leaf(&mut self, address: u64, permissions: u64) -> Result<u64, Fault> {
        let page = address & !4095;
        if let Some(&leaf) = self.leaves.get(&page) {
            return Ok(leaf);
        }
        let mut table = self.root;
        for shift in [39, 30, 21] {
            let slot = table + ((address >> shift) & 511) * 8;
            let mut next = self.machine.ram_read(slot, 8)?;
            if next == 0 {
                next = self.allocate() | 3;
                self.machine.physical_write(slot, 8, next)?;
            }
            table = next & ((1 << 40) - 1) & !4095;
        }
        let slot = table + ((address >> 12) & 511) * 8;
        let physical = self.allocate();
        self.machine.physical_write(slot, 8, physical | 0x403 | permissions)?;
        self.leaves.insert(page, slot);
        Ok(slot)
    }

    fn physical(&mut self, address: u64, permissions: u64) -> Result<u64, Fault> {
        let leaf = self.leaf(address, permissions)?;
        Ok((self.machine.ram_read(leaf, 8)? & ((1 << 40) - 1) & !4095) | (address & 4095))
    }

    fn write(&mut self, address: u64, bytes: &[u8], permissions: u64) -> Result<(), Fault> {
        for (offset, &byte) in bytes.iter().enumerate() {
            let physical = self.physical(address + offset as u64, permissions)?;
            self.machine.physical_write(physical, 1, u64::from(byte))?;
        }
        Ok(())
    }

    fn number(&mut self, address: u64, value: u64, count: usize, permissions: u64) -> Result<(), Fault> {
        self.write(address, &value.to_le_bytes()[..count], permissions)
    }

    fn permissions(&mut self, address: u64, permissions: u64) -> Result<(), Fault> {
        let leaf = self.leaf(address, permissions)?;
        let physical = self.machine.ram_read(leaf, 8)? & ((1 << 40) - 1) & !4095;
        self.machine.physical_write(leaf, 8, physical | 0x403 | permissions)
    }

    fn observation(&self) -> [u8; 8] {
        observe(&self.machine).to_le_bytes()
    }
}

#[test]
fn root_readonly_and_pid_one_are_observed_without_mutating_machine() -> Result<(), Fault> {
    let fixture = Fixture::new()?;
    let before = fixture.machine.snapshot();
    assert_eq!(fixture.observation(), [1, 2, 2, 2, 0, 0, 0, 0]);
    assert_eq!(fixture.machine.snapshot(), before);
    Ok(())
}

#[test]
fn root_writable_unpublished_and_current_kernel_other_categories() -> Result<(), Fault> {
    let mut f = Fixture::new()?;
    f.number(MOUNT + 0x70, 0x84010, 4, NX)?;
    assert_eq!(f.observation()[1], 3);
    f.number(ROOT_GLOBAL, 0, 8, NX)?;
    assert_eq!(f.observation()[1], 1);
    f.number(THREAD_RO + 0x18, 0, 8, RO | NX)?;
    f.number(THREAD_RO + 0x28, KERNPROC, 8, RO | NX)?;
    assert_eq!(&f.observation()[2..4], &[1, 1]);
    f.number(THREAD_RO + 0x18, PROC, 8, RO | NX)?;
    f.number(PROC + 0x60, 72, 4, NX)?;
    assert_eq!(&f.observation()[2..4], &[3, 1]);
    Ok(())
}

#[test]
fn each_root_discriminator_refuses_without_raw_values_or_owner_inference() -> Result<(), Fault> {
    for (address, value, count) in [
        (VNODE + 0x54, 0, 4),
        (VNODE + 0x71, 1, 1),
        (MOUNT + 0x70, 1, 4),
        (ROOT_GLOBAL, 0x10000, 8),
        (VNODE + 0xd8, 0, 8),
    ] {
        let mut f = Fixture::new()?;
        f.number(address, value, count, NX)?;
        let before = f.machine.snapshot();
        let observation = f.observation();
        assert_eq!(observation[1], 0);
        assert_ne!(observation[4], 0);
        assert_eq!(&observation[2..4], &[2, 2]);
        assert_eq!(f.machine.snapshot(), before);
    }
    Ok(())
}

#[test]
fn corrupt_each_code_guard_fails_only_its_own_subobservation() -> Result<(), Fault> {
    for root in [true, false] {
        for guard in if root { ROOT_GUARDS } else { OWNER_GUARDS } {
            let mut f = Fixture::new()?;
            f.write(guard.address, &[guard.bytes[0] ^ 1], RO)?;
            let value = f.observation();
            assert_eq!(value[if root { 1 } else { 2 }], 0);
            assert_ne!(value[if root { 4 } else { 5 }], 0);
            assert_ne!(value[if root { 2 } else { 1 }], 0);
        }
    }
    Ok(())
}

#[test]
fn permissions_and_mmu_off_fail_closed_and_preserve_full_state() -> Result<(), Fault> {
    for (address, permissions, root) in [
        (ROOT_GLOBAL, NX | 64, true),
        (VNODE + 0xd8, 0, true),
        (ROOT_GUARDS[0].address, 0, true),
        (ROOT_GUARDS[0].address, RO | NX, true),
        (THREAD_RO, NX, false),
    ] {
        let mut f = Fixture::new()?;
        f.permissions(address, permissions)?;
        let before = f.machine.snapshot();
        let value = f.observation();
        assert_eq!(value[if root { 1 } else { 2 }], 0);
        assert_ne!(value[if root { 4 } else { 5 }], 0);
        assert_eq!(f.machine.snapshot(), before);
    }
    let mut f = Fixture::new()?;
    f.machine.cpu.sctlr = 0;
    assert_eq!(&f.observation()[1..4], &[0, 0, 0]);
    Ok(())
}

pub(super) fn synthetic_machine() -> Result<Machine, Fault> {
    Ok(Fixture::new()?.machine)
}

#[test]
fn exact_logical_data_code_piece_and_table_budgets() -> Result<(), Fault> {
    let fixture = Fixture::new()?;
    let mut reader = Reader::new(&fixture.machine);
    assert_eq!(
        current_owner(&mut reader),
        Ok((CurrentProc::PidOne, CurrentTask::Other))
    );
    assert_eq!(root_mount(&mut reader), Ok(RootMount::ReadOnly));
    assert_eq!(
        (
            reader.data_reads,
            reader.data_bytes,
            reader.code_bytes,
            reader.data_pieces
        ),
        (21, 149, 852, 23)
    );
    assert!(reader.table_pages_len <= 96);
    for budget in 0..4 {
        let mut reader = Reader::new(&fixture.machine);
        match budget {
            0 => reader.data_reads = 32,
            1 => reader.data_bytes = 208,
            2 => reader.code_bytes = 1024,
            _ => {
                reader.table_pages_len = 96;
                for (index, slot) in reader.table_pages.iter_mut().enumerate() {
                    *slot = 1000 + index;
                }
            }
        }
        assert_eq!(root_mount(&mut reader), Err(Refusal::Budget));
    }
    Ok(())
}

#[test]
fn owner_zone_backlink_range_and_readonly_guards_are_independent_of_root() -> Result<(), Fault> {
    for (address, value, width, permissions) in [
        (THREAD_RO, THREAD + 8, 8, RO | NX),
        (METADATA + ((THREAD_RO >> 10) & 0x0000_000f_ffff_fff0), 2, 2, NX),
        (METADATA + ((PROC >> 10) & 0x0000_000f_ffff_fff0), 24, 2, NX),
        (0xffff_fe00_0798_9df0, u64::MAX, 8, NX),
        (0xffff_fe00_0710_0d20, 0, 4, RO | NX),
    ] {
        let mut fixture = Fixture::new()?;
        fixture.number(address, value, width, permissions)?;
        let before = fixture.machine.snapshot();
        let value = fixture.observation();
        assert_eq!(value[1], 2);
        assert_eq!(&value[2..4], &[0, 0]);
        assert_ne!(value[5], 0);
        assert_eq!(fixture.machine.snapshot(), before);
    }
    Ok(())
}

fn mapping_machine(shift: u32, block: bool, permission: u64) -> Result<(Machine, u64, u64), Fault> {
    let mut machine = Fixture::new()?.machine;
    machine.ram.fill(0);
    let page = 1_u64 << shift;
    let root = machine.base + page;
    let virtual_address = 0xffff_8000_0010_0000_u64;
    let physical = machine.base + 0x10_0000;
    machine.cpu.translation.ttbr[1] = root;
    machine.cpu.translation.tcr = (16 << 16) | ((if shift == 12 { 2 } else { 1 }) << 30);
    machine.cpu.translation.mair = 0xff;
    machine.cpu.sctlr = 1;
    let bits = shift - 3;
    let levels = (48_u32 - shift).div_ceil(bits);
    let first = 4 - levels;
    let mut table = root;
    let last = if block { 2 } else { 3 };
    for level in first..=last {
        let bit_shift = shift + bits * (3 - level);
        let index_bits = if level == first {
            48 - shift - bits * (levels - 1)
        } else {
            bits
        };
        let index = (virtual_address >> bit_shift) & ((1_u64 << index_bits) - 1);
        let slot = table + index * 8;
        let descriptor = if level == last {
            let output = if block { machine.base } else { physical };
            output | 0x401 | if block { 0 } else { 2 } | permission
        } else {
            (table + page) | 3
        };
        machine.physical_write(slot, 8, descriptor)?;
        table += page;
    }
    machine.physical_write(physical, 8, 0x4a62_c18d_09fe_a523)?;
    Ok((machine, virtual_address, root))
}

#[test]
fn same_translator_handles_4k_16k_pages_and_blocks_without_state_changes() -> Result<(), Fault> {
    for shift in [12, 14] {
        for block in [false, true] {
            let (machine, address, _) = mapping_machine(shift, block, NX)?;
            let before = machine.snapshot();
            let value = machine
                .observer_ram_read(address, 8, Policy::Data)
                .map_err(|_| Fault::Device)?;
            assert_eq!(value.value, 0x4a62_c18d_09fe_a523);
            assert!(value.table_pages_len > 0 && value.table_pages_len <= 4);
            assert_eq!(machine.snapshot(), before);
        }
    }
    Ok(())
}

#[test]
fn descriptor_permissions_compose_table_and_leaf_ap_pxn_wxn() -> Result<(), Fault> {
    for shift in [12, 14] {
        let (mut machine, address, root) = mapping_machine(shift, false, RO)?;
        assert!(machine.observer_ram_read(address, 4, Policy::Code).is_ok());
        let top_shift = if shift == 12 { 39 } else { 47 };
        let slot = root + ((address >> top_shift) & (if shift == 12 { 511 } else { 1 })) * 8;
        let descriptor = machine.ram_read(slot, 8)?;
        machine.physical_write(slot, 8, descriptor | (1 << 59))?;
        assert!(machine.observer_ram_read(address, 4, Policy::Code).is_err());
        machine.physical_write(slot, 8, descriptor)?;
        machine.cpu.sctlr |= 1 << 19;
        assert!(machine.observer_ram_read(address, 4, Policy::Code).is_ok());
        let (mut writable, address, root) = mapping_machine(shift, false, 0)?;
        let slot = root + ((address >> top_shift) & (if shift == 12 { 511 } else { 1 })) * 8;
        let descriptor = writable.ram_read(slot, 8)?;
        assert!(writable.observer_ram_read(address, 4, Policy::Code).is_err());
        writable.physical_write(slot, 8, descriptor | (1 << 62))?;
        assert!(writable.observer_ram_read(address, 4, Policy::Code).is_ok());
        let (mut user, address, root) = mapping_machine(shift, false, RO | 64)?;
        let slot = root + ((address >> top_shift) & (if shift == 12 { 511 } else { 1 })) * 8;
        let descriptor = user.ram_read(slot, 8)?;
        assert!(user.observer_ram_read(address, 4, Policy::Code).is_err());
        user.physical_write(slot, 8, descriptor | (1 << 61))?;
        assert!(user.observer_ram_read(address, 4, Policy::Code).is_ok());
    }
    Ok(())
}

#[test]
fn observer_refuses_device_attributes_mmio_and_malformed_tables_without_io() -> Result<(), Fault> {
    let (mut machine, address, root) = mapping_machine(12, false, NX)?;
    machine.console_input(b"SYNTHETIC_CONSOLE_SENTINEL");
    machine.cpu.translation.mair = 0;
    let before = machine.snapshot();
    assert!(machine.observer_ram_read(address, 8, Policy::Data).is_err());
    assert_eq!(machine.snapshot(), before);
    machine.cpu.translation.mair = 0xff;
    let top_slot = root + ((address >> 39) & 511) * 8;
    for descriptor in [0, crate::UART | 3, u64::MAX] {
        machine.physical_write(top_slot, 8, descriptor)?;
        let before = machine.snapshot();
        assert!(machine.observer_ram_read(address, 8, Policy::Data).is_err());
        assert_eq!(machine.snapshot(), before);
    }
    for width in [0, 3, 16, usize::MAX] {
        assert!(machine.observer_ram_read(address, width, Policy::Data).is_err());
    }
    Ok(())
}

#[test]
fn table_budget_reserves_four_walk_slots_before_any_pte_read() -> Result<(), Fault> {
    let fixture = Fixture::new()?;
    for existing in [93, 94, 95, 96] {
        let mut reader = Reader::new(&fixture.machine);
        reader.table_pages_len = existing;
        assert_eq!(
            reader.read::<4>(ROOT_GUARDS[0].address, Policy::Code),
            Err(Refusal::Budget)
        );
        assert_eq!(reader.table_pages_len, existing);
    }
    Ok(())
}

#[test]
#[ignore = "requires an explicit new synthetic fixture output directory"]
fn emit_synthetic_boot_observation_fixture() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::path::PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_SYNTHETIC_OUT")
            .ok_or("explicit synthetic output directory required")?,
    );
    let fixture = Fixture::new().map_err(|_| std::io::Error::other("synthetic fixture construction failed"))?;
    assert_eq!(fixture.observation(), [1, 2, 2, 2, 0, 0, 0, 0]);
    std::fs::create_dir(&output)?;
    let mut snapshot = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output.join("synthetic.snapshot"))?;
    let bytes = fixture.machine.snapshot();
    snapshot.write_all(&bytes)?;
    let metadata = serde_json::json!({
        "schema": "synthetic-boot-observation-fixture-v1", "synthetic_only": true,
        "real_guest": false, "snapshot_bytes": bytes.len(), "ram_bytes": fixture.machine.ram.len(),
        "expected_observation_bytes": [1, 2, 2, 2, 0, 0, 0, 0], "guard_bytes": 852,
        "snapshot_file": "synthetic.snapshot", "guest_instructions_executed": 0
    });
    let mut manifest = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output.join("fixture.json"))?;
    serde_json::to_writer_pretty(&mut manifest, &metadata)?;
    manifest.write_all(b"\n")?;
    Ok(())
}

#[test]
fn failed_owner_walk_keeps_reservation_before_independent_root_reads() -> Result<(), Fault> {
    let mut fixture = Fixture::new()?;
    fixture.permissions(OWNER_GUARDS[0].address, 0)?;
    let mut reader = Reader::new(&fixture.machine);
    reader.table_pages_len = 89;
    for (index, page) in reader.table_pages[..89].iter_mut().enumerate() {
        *page = 1000 + index;
    }
    assert!(current_owner(&mut reader).is_err());
    assert_eq!(
        reader.read::<4>(ROOT_GUARDS[0].address, Policy::Code),
        Err(Refusal::Budget)
    );
    Ok(())
}

#[test]
fn negative_pid_preserves_task_without_claiming_failed_owner() -> Result<(), Fault> {
    for (task, expected) in [(TASK, 2), (KERNPROC, 1)] {
        let mut fixture = Fixture::new()?;
        fixture.number(PROC + 0x60, u64::from(u32::MAX), 4, NX)?;
        fixture.number(THREAD_RO + 0x28, task, 8, RO | NX)?;
        assert_eq!(fixture.observation(), [1, 2, 0, expected, 0, 0, 0, 0]);
    }
    Ok(())
}

#[test]
fn explicit_supervisor_observation_in_el0_preserves_state_and_refuses_user_mapping() -> Result<(), Fault> {
    let mut fixture = Fixture::new()?;
    fixture.machine.cpu.mode = Mode::User;
    let before = fixture.machine.snapshot();
    assert_eq!(fixture.observation(), [1, 2, 2, 2, 0, 0, 0, 0]);
    assert_eq!(fixture.machine.snapshot(), before);
    fixture.permissions(ROOT_GLOBAL, NX | 64)?;
    let before = fixture.machine.snapshot();
    let refused = fixture.observation();
    assert_eq!(refused[1], 0);
    assert_ne!(refused[4], 0);
    assert_eq!(&refused[2..4], &[2, 2]);
    assert_eq!(refused[5], 0);
    assert_eq!(fixture.machine.snapshot(), before);
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[test]
fn v2_current_name_uses_actual_memory_and_preserves_v1_and_full_state() -> Result<(), Fault> {
    let mut fixture = Fixture::new()?;
    fixture.write(PROC + 0x57c, b"launchd\0", NX)?;
    for guard in NAME_GUARDS {
        fixture.write(guard.address, guard.bytes, RO)?;
    }
    let before = fixture.machine.snapshot();
    assert_eq!(observe_v2(&fixture.machine).to_le_bytes(), [2, 2, 2, 2, 0, 0, 1, 0]);
    assert_eq!(fixture.observation(), [1, 2, 2, 2, 0, 0, 0, 0]);
    assert_eq!(fixture.machine.snapshot(), before);
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
fn hint_fixture(name: &[u8]) -> Result<Fixture, Fault> {
    let mut fixture = Fixture::new()?;
    for guard in NAME_GUARDS {
        fixture.write(guard.address, guard.bytes, RO)?;
    }
    fixture.write(PROC + 0x57c, &[0; 17], NX)?;
    fixture.write(PROC + 0x57c, name, NX)?;
    Ok(fixture)
}

#[cfg(feature = "boot-observation-v2")]
#[test]
fn v2_name_dictionary_is_exact_nul_bounded_and_never_infers_identity() -> Result<(), Fault> {
    for (name, hint, refusal) in [
        (&b"launchd\0"[..], NameHint::Launchd, NameRefusal::None),
        (b"launchctl\0", NameHint::Launchctl, NameRefusal::None),
        (b"trogon-sandbox-d\0", NameHint::ManagedInitPrefix, NameRefusal::None),
        (b"trogon-sandbox-a\0", NameHint::ActorAgentPrefix, NameRefusal::None),
        (b"launchd-extra\0", NameHint::Other, NameRefusal::None),
        (b"LAUNCHD\0", NameHint::Other, NameRefusal::None),
        (b"\xff\xfe\0", NameHint::Other, NameRefusal::None),
        (b"0123456789abcdef\0", NameHint::Other, NameRefusal::None),
        (b"0123456789abcdefg", NameHint::Unavailable, NameRefusal::MissingNul),
        (b"\0", NameHint::Unavailable, NameRefusal::Empty),
        (b"launchd\0private", NameHint::Launchd, NameRefusal::None),
    ] {
        let fixture = hint_fixture(name)?;
        let before = fixture.machine.snapshot();
        assert_eq!(
            observe_v2(&fixture.machine).to_le_bytes(),
            [2, 2, 2, 2, 0, 0, hint as u8, refusal as u8]
        );
        assert_eq!(fixture.observation(), [1, 2, 2, 2, 0, 0, 0, 0]);
        assert_eq!(fixture.machine.snapshot(), before);
    }
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[test]
fn v2_each_name_code_guard_refuses_after_base_categories_without_state_change() -> Result<(), Fault> {
    for guard in NAME_GUARDS {
        for index in 0..guard.bytes.len() {
            let mut fixture = hint_fixture(b"launchd\0")?;
            fixture.write(guard.address + index as u64, &[guard.bytes[index] ^ 1], RO)?;
            let before = fixture.machine.snapshot();
            assert_eq!(
                observe_v2(&fixture.machine).to_le_bytes(),
                [2, 2, 2, 2, 0, 0, 0, NameRefusal::Code as u8]
            );
            assert_eq!(fixture.machine.snapshot(), before);
        }
    }
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[test]
fn v2_partial_owner_negative_pid_and_small_proc_never_read_a_name() -> Result<(), Fault> {
    let mut fixture = hint_fixture(b"launchd\0")?;
    fixture.number(PROC + 0x60, u64::from(u32::MAX), 4, NX)?;
    assert_eq!(
        observe_v2(&fixture.machine).to_le_bytes(),
        [2, 2, 0, 2, 0, 0, 0, NameRefusal::OwnerUnavailable as u8]
    );
    fixture.number(PROC + 0x60, 1, 4, NX)?;
    fixture.number(0xffff_fe00_0798_9df0, 0x58c, 8, NX)?;
    assert_eq!(
        observe_v2(&fixture.machine).to_le_bytes(),
        [2, 2, 2, 2, 0, 0, 0, NameRefusal::ProcRange as u8]
    );
    fixture.number(THREAD_RO, THREAD + 8, 8, RO | NX)?;
    let before = fixture.machine.snapshot();
    let observation = observe_v2(&fixture.machine).to_le_bytes();
    assert_eq!(observation[1], 2);
    assert_eq!(&observation[2..4], &[0, 0]);
    assert_ne!(observation[5], 0);
    assert_eq!(&observation[6..], &[0, NameRefusal::OwnerUnavailable as u8]);
    assert_eq!(fixture.machine.snapshot(), before);
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[test]
fn v2_name_permission_translation_and_each_budget_refuse_without_mutation() -> Result<(), Fault> {
    for failure in 0..7 {
        let mut fixture = hint_fixture(b"launchd\0")?;
        if failure == 0 {
            fixture.permissions(PROC, NX | 64)?;
        }
        if failure == 1 {
            let slot = fixture.leaf(PROC, NX)?;
            fixture.machine.physical_write(slot, 8, 0)?;
        }
        let before = fixture.machine.snapshot();
        let mut reader = Reader::new(&fixture.machine);
        reader.validated_proc = Some(ValidatedProc {
            address: PROC,
            size: 0x1000,
        });
        match failure {
            2 => reader.data_reads = 32,
            3 => reader.data_bytes = 208,
            4 => reader.code_bytes = 1024,
            5 => reader.table_pages_len = 96,
            6 => reader.pending_table_pages = 96,
            _ => {}
        }
        let expected = match failure {
            0 => NameRefusal::Permission,
            1 => NameRefusal::Translation,
            _ => NameRefusal::Budget,
        };
        assert_eq!(current_name(&mut reader), Err(expected));
        assert_eq!(fixture.machine.snapshot(), before);
    }
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[test]
fn v2_success_keeps_original_caps_and_base_sampling_then_name_order() -> Result<(), Fault> {
    let fixture = hint_fixture(b"launchctl\0")?;
    let mut reader = Reader::new(&fixture.machine);
    assert_eq!(
        current_owner(&mut reader),
        Ok((CurrentProc::PidOne, CurrentTask::Other))
    );
    assert_eq!(root_mount(&mut reader), Ok(RootMount::ReadOnly));
    assert_eq!(current_name(&mut reader), Ok(NameHint::Launchctl));
    assert_eq!(
        (
            reader.data_reads,
            reader.data_bytes,
            reader.code_bytes,
            reader.data_pieces
        ),
        (26, 166, 908, 28)
    );
    assert!(reader.table_pages_len <= 96);
    assert_eq!(reader.pending_table_pages, 0);
    Ok(())
}

#[cfg(feature = "boot-observation-v2")]
#[test]
#[ignore = "requires an explicit new synthetic fixture output directory"]
fn emit_synthetic_boot_observation_v2_fixture() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::path::PathBuf::from(
        SystemEnv
            .var_os("SANDBOX_BOOT_OBSERVATION_SYNTHETIC_OUT")
            .ok_or("explicit synthetic output directory required")?,
    );
    let fixture =
        hint_fixture(b"launchd\0").map_err(|_| std::io::Error::other("synthetic fixture construction failed"))?;
    assert_eq!(observe_v2(&fixture.machine).to_le_bytes(), [2, 2, 2, 2, 0, 0, 1, 0]);
    std::fs::create_dir(&output)?;
    let bytes = fixture.machine.snapshot();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output.join("synthetic.snapshot"))?
        .write_all(&bytes)?;
    let metadata = serde_json::json!({"schema":"synthetic-boot-observation-fixture-v2","synthetic_only":true,"real_guest":false,"snapshot_bytes":bytes.len(),"ram_bytes":fixture.machine.ram.len(),"expected_observation_bytes":[2,2,2,2,0,0,1,0],"guard_bytes":908,"snapshot_file":"synthetic.snapshot","guest_instructions_executed":0});
    let mut manifest = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output.join("fixture.json"))?;
    serde_json::to_writer_pretty(&mut manifest, &metadata)?;
    manifest.write_all(b"\n")?;
    Ok(())
}
