use super::*;
use crate::{GpuConfig, telemetry::instruction_translation::walks};
use std::{
    io::Write,
    sync::atomic::{AtomicUsize, Ordering},
};
use trogon_std::env::{ReadEnv, SystemEnv};

fn mapped_machine(page_shift: u32) -> Result<Machine, Fault> {
    let mut image = vec![0; 68];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image[64..68].copy_from_slice(&0xd503_201f_u32.to_le_bytes());
    let mut machine = Machine::boot(&image, 1)?;
    let page = 1_u64 << page_shift;
    let root = machine.base + page;
    let middle = machine.base + 2 * page;
    let leaf = machine.base + 3 * page;
    let code = machine.base + 4 * page;
    machine.physical_write(root, 8, middle | 3)?;
    machine.physical_write(middle, 8, leaf | 3)?;
    machine.physical_write(leaf, 8, code | 0x403)?;
    machine.physical_write(code, 4, 0xd503_201f)?;
    machine.physical_write(code + 4, 4, 0x17ff_ffff)?;
    machine.cpu.translation.ttbr[0] = root;
    machine.cpu.translation.tcr = 25 | if page_shift == 14 { 2 << 14 } else { 0 };
    machine.cpu.translation.mair = 0xff;
    machine.cpu.sctlr = 1;
    machine.cpu.pc = 0;
    Ok(machine)
}

#[test]
fn instruction_fetch_memo_reuses_walk_for_both_granules_without_serialized_state() -> Result<(), Fault> {
    for page_shift in [12, 14] {
        let mut machine = mapped_machine(page_shift)?;
        let snapshot = machine.snapshot();
        let before = walks();
        assert_eq!(machine.read_virtual(0, 4, Access::Execute)?, 0xd503_201f);
        assert_eq!(machine.snapshot(), snapshot);
        for _ in 0..128 {
            machine.instruction()?;
        }
        assert_eq!(machine.cpu.retired, 128);
        assert_eq!(walks() - before, 1, "granule shift {page_shift}");
        let mut restored = Machine::restore(&machine.snapshot())?;
        let before = walks();
        restored.instruction()?;
        assert_eq!(walks() - before, 1);
        assert_eq!(restored.cpu.retired, 129);
    }
    Ok(())
}

fn compare_with_fresh_walk(machine: &mut Machine, address: u64, bytes: usize) -> Result<(), Fault> {
    let mut reference = Machine::restore(&machine.snapshot())?;
    let actual = machine.read_virtual(address, bytes, Access::Execute);
    let expected = reference.read_virtual(address, bytes, Access::Execute);
    assert_eq!(actual.is_ok(), expected.is_ok(), "{actual:?} versus {expected:?}");
    match (actual, expected) {
        (Ok(a), Ok(b)) => assert_eq!(a, b),
        (Err(a), Err(b)) => {
            assert_eq!(std::mem::discriminant(&a), std::mem::discriminant(&b));
            match (a, b) {
                (
                    Fault::Translation {
                        address: a,
                        access: aa,
                        fsc: af,
                    },
                    Fault::Translation {
                        address: b,
                        access: ba,
                        fsc: bf,
                    },
                ) => assert_eq!((a, aa, af), (b, ba, bf)),
                (Fault::Address(a), Fault::Address(b)) => assert_eq!(a, b),
                _ => {}
            }
        }
        _ => {}
    }
    assert_eq!(machine.snapshot(), reference.snapshot());
    Ok(())
}

#[test]
fn instruction_fetch_memo_revalidates_every_table_and_leaf_descriptor() -> Result<(), Fault> {
    for shift in [12, 14] {
        for depth in 1..=3 {
            for mask in [1, 1 << 10, 1 << 53, 1 << 54, 1 << 59, 1 << 60, 1 << 61, 1 << 62] {
                let mut m = mapped_machine(shift)?;
                m.read_virtual(0, 4, Access::Execute)?;
                let descriptor = m.base + (depth << shift);
                let original = m.physical_read(descriptor, 8)?;
                m.physical_write(descriptor, 8, original ^ mask)?;
                let before = walks();
                compare_with_fresh_walk(&mut m, 0, 4)?;
                assert_eq!(walks() - before, 2, "shift={shift} depth={depth} mask={mask:x}");
            }
        }
        let mut m = mapped_machine(shift)?;
        let leaf = m.base + (3 << shift);
        let replacement = m.base + (5 << shift);
        m.physical_write(replacement, 4, 0x1400_0000)?;
        m.read_virtual(0, 4, Access::Execute)?;
        let offset = m.ram_range(leaf, 8)?.start;
        m.ram[offset..offset + 8].copy_from_slice(&(replacement | 0x403).to_le_bytes());
        compare_with_fresh_walk(&mut m, 0, 4)?;
        assert_eq!(m.read_virtual(0, 4, Access::Execute)?, 0x1400_0000);
    }
    Ok(())
}

#[test]
fn instruction_fetch_memo_keys_controls_mode_and_ram_identity() -> Result<(), Fault> {
    let changes: [fn(&mut Machine); 12] = [
        |m| m.cpu.translation.ttbr[0] ^= 0x4000,
        |m| m.cpu.translation.ttbr[1] ^= 0x4000,
        |m| m.cpu.translation.tcr ^= 1,
        |m| m.cpu.translation.tcr ^= 1 << 7,
        |m| m.cpu.translation.tcr ^= 1 << 14,
        |m| m.cpu.translation.tcr ^= 1 << 37,
        |m| m.cpu.translation.mair ^= 0xff,
        |m| m.cpu.sctlr ^= 1,
        |m| m.cpu.sctlr ^= 1 << 19,
        |m| m.cpu.mode = Mode::User,
        |m| m.cpu.mode = Mode::KernelThread,
        |m| m.cpu.pan = true,
    ];
    for shift in [12, 14] {
        for change in changes {
            let mut m = mapped_machine(shift)?;
            m.read_virtual(0, 4, Access::Execute)?;
            change(&mut m);
            let before = walks();
            compare_with_fresh_walk(&mut m, 0, 4)?;
            assert_eq!(walks() - before, 2);
        }
        let mut m = mapped_machine(shift)?;
        m.read_virtual(0, 4, Access::Execute)?;
        let original = std::mem::replace(&mut m.ram, vec![0; 1 << 20]);
        m.ram.copy_from_slice(&original);
        let before = walks();
        compare_with_fresh_walk(&mut m, 0, 4)?;
        assert_eq!(walks() - before, 2);
        m.base += 4096;
        compare_with_fresh_walk(&mut m, 0, 4)?;
    }
    Ok(())
}

#[test]
fn instruction_fetch_memo_keeps_code_and_device_reads_live_and_replaces_subpages() -> Result<(), Fault> {
    for shift in [12, 14] {
        let mut m = mapped_machine(shift)?;
        m.read_virtual(0, 4, Access::Execute)?;
        let before = walks();
        m.physical_write(m.base + (4 << shift), 4, 0x1400_0000)?;
        assert_eq!(m.read_virtual(0, 4, Access::Execute)?, 0x1400_0000);
        assert_eq!(walks() - before, 0);
        for address in [4096, 0] {
            compare_with_fresh_walk(&mut m, address, 4)?;
        }
        let leaf = m.base + (3 << shift);
        m.physical_write(leaf, 8, 0x0800_0403)?;
        let original = m.read_virtual(0, 4, Access::Execute)?;
        m.physical_write(0x0800_0000, 4, 0x12)?;
        let before = walks();
        let changed = m.read_virtual(0, 4, Access::Execute)?;
        assert_ne!(original, changed);
        assert_eq!(walks() - before, 0);
    }
    Ok(())
}

#[test]
fn instruction_fetch_memo_preserves_alias_store_and_network_dma_descriptor_coherence() -> Result<(), Fault> {
    for shift in [12, 14] {
        let mut m = mapped_machine(shift)?;
        let page = 1_u64 << shift;
        let leaf = m.base + 3 * page;
        let replacement = m.base + 5 * page;
        m.physical_write(leaf + 8, 8, leaf | 0x403)?;
        m.physical_write(replacement, 4, 0x1400_0000)?;
        m.read_virtual(0, 4, Access::Execute)?;
        m.store(page, 8, replacement | 0x403)?;
        assert_eq!(m.read_virtual(0, 4, Access::Execute)?, 0x1400_0000);
        m.physical_write(leaf, 8, (m.base + 4 * page) | 0x403)?;
        m.read_virtual(0, 4, Access::Execute)?;
        m.attach_read_only_disk(4096, 4096, 0, &[0])?;
        let config = crate::virtio_pci::ECAM + crate::virtio_pci::NET_FUNCTION;
        let bar = 0x1000_4000;
        m.physical_write(config + 16, 4, bar)?;
        m.physical_write(config + 4, 2, 6)?;
        for (off, size, value) in [
            (20, 1, 3),
            (8, 4, 1),
            (12, 4, 1),
            (8, 4, 0),
            (12, 4, 0x10020),
            (20, 1, 11),
            (22, 2, 0),
            (24, 2, 1),
        ] {
            m.physical_write(bar + off, size, value)?;
        }
        let descriptors = m.base + 0x80000;
        let avail = descriptors + 64;
        let used = descriptors + 96;
        m.physical_write(descriptors, 8, leaf - 12)?;
        m.physical_write(descriptors + 8, 4, 26)?;
        m.physical_write(descriptors + 12, 2, 2)?;
        m.physical_write(avail + 2, 2, 1)?;
        for (off, value) in [(32, descriptors), (40, avail), (48, used)] {
            m.physical_write(bar + off, 8, value)?;
        }
        m.physical_write(bar + 28, 2, 1)?;
        m.physical_write(bar + 20, 1, 15)?;
        m.set_network_link(true);
        let mut frame = [0; 14];
        frame[..8].copy_from_slice(&(replacement | 0x403).to_le_bytes());
        assert!(m.receive_frame(&frame)?);
        compare_with_fresh_walk(&mut m, 0, 4)?;
        assert_eq!(m.read_virtual(0, 4, Access::Execute)?, 0x1400_0000);
    }
    Ok(())
}

#[test]
fn instruction_fetch_memo_handles_upper_regime_blocks_and_unsupported_fetches() -> Result<(), Fault> {
    for shift in [12, 14] {
        let mut m = mapped_machine(shift)?;
        m.cpu.translation.ttbr[1] = m.cpu.translation.ttbr[0];
        m.cpu.translation.tcr |= (25 << 16) | if shift == 12 { 2 << 30 } else { 1 << 30 };
        let upper = 0xffff_ff80_0000_0000;
        assert_eq!(m.read_virtual(upper, 4, Access::Execute)?, 0xd503_201f);
        let before = walks();
        assert_eq!(m.read_virtual(upper, 4, Access::Execute)?, 0xd503_201f);
        assert_eq!(walks() - before, 0);
        let middle = m.base + (2 << shift);
        m.physical_write(m.base, 4, 0x1400_0000)?;
        m.physical_write(middle, 8, m.base | 0x401)?;
        compare_with_fresh_walk(&mut m, upper, 4)?;
        assert_eq!(m.read_virtual(upper, 4, Access::Execute)?, 0x1400_0000);
        for (address, bytes) in [(upper, 8), (upper + 4094, 4)] {
            let before = walks();
            compare_with_fresh_walk(&mut m, address, bytes)?;
            compare_with_fresh_walk(&mut m, address, bytes)?;
            assert_eq!(walks() - before, 4);
        }
    }
    Ok(())
}

#[test]
fn instruction_fetch_memo_tracks_upper_remaps_user_xn_and_subpage_replacement() -> Result<(), Fault> {
    for shift in [12, 14] {
        for depth in [1, 2] {
            let mut m = mapped_machine(shift)?;
            let page = 1_u64 << shift;
            let alternative = m.base + 6 * page;
            let code = m.base + 8 * page;
            m.physical_write(code, 4, 0x1400_0000)?;
            if depth == 1 {
                m.physical_write(alternative, 8, (m.base + 7 * page) | 3)?;
                m.physical_write(m.base + 7 * page, 8, code | 0x403)?;
            } else {
                m.physical_write(alternative, 8, code | 0x403)?;
            }
            m.read_virtual(0, 4, Access::Execute)?;
            m.physical_write(m.base + depth * page, 8, alternative | 3)?;
            compare_with_fresh_walk(&mut m, 0, 4)?;
            assert_eq!(m.read_virtual(0, 4, Access::Execute)?, 0x1400_0000);
        }
        let mut m = mapped_machine(shift)?;
        let page = 1_u64 << shift;
        let leaf = m.base + 3 * page;
        m.physical_write(leaf, 8, (m.base + 4 * page) | 0x4c3)?;
        m.cpu.mode = Mode::User;
        m.read_virtual(0, 4, Access::Execute)?;
        m.physical_write(leaf, 8, (m.base + 4 * page) | 0x4c3 | (1 << 54))?;
        compare_with_fresh_walk(&mut m, 0, 4)?;
        let mut m = mapped_machine(shift)?;
        m.ram.reserve(1 << 20);
        if shift == 12 {
            m.physical_write(leaf + 8, 8, (m.base + 5 * page) | 0x403)?;
        }
        let before = walks();
        for address in [0, 4096, 0] {
            m.read_virtual(address, 4, Access::Execute)?;
        }
        assert_eq!(walks() - before, 3);
        let allocation = m.ram.as_ptr();
        m.ram.resize(2 << 20, 0);
        assert_eq!(m.ram.as_ptr(), allocation);
        let before = walks();
        compare_with_fresh_walk(&mut m, 0, 4)?;
        assert_eq!(walks() - before, 2);
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum ArtifactError {
    #[error("fixture machine fault: {0:?}")]
    Machine(Fault),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
impl From<Fault> for ArtifactError {
    fn from(value: Fault) -> Self {
        Self::Machine(value)
    }
}

fn retain_fetch_case(machine: &Machine, address: u64) -> Result<(), ArtifactError> {
    retain_fetch_steps(machine, address, 1)
}

fn retain_fetch_steps(machine: &Machine, address: u64, steps: usize) -> Result<(), ArtifactError> {
    let Some(directory) = SystemEnv.var_os("ARM64_FETCH_MEMO_CORPUS") else {
        return Ok(());
    };
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let directory = std::path::PathBuf::from(directory);
    let mut execution = Machine::restore(&machine.snapshot())?;
    execution.attach_read_only_disk(4096, 4096, 0, &[0])?;
    execution.set_network_link(false);
    execution.cpu.pc = address;
    let input = execution.snapshot();
    let _ = execution.read_virtual(address, 4, Access::Execute);
    for _ in 0..steps {
        execution.instruction()?;
    }
    std::fs::create_dir_all(&directory)?;
    let name = format!("{:04}", NEXT.fetch_add(1, Ordering::Relaxed));
    std::fs::write(directory.join(format!("{name}.input")), input)?;
    std::fs::write(directory.join(format!("{name}.expected")), execution.snapshot())?;
    let mut manifest = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("cases.tsv"))?;
    writeln!(manifest, "{name}\t{steps}")?;
    Ok(())
}

#[test]
#[ignore = "requires operator-provided synthetic16KiB initial and expected states"]
fn instruction_fetch_memo_synthetic_native_matches_frozen_baseline_state() -> Result<(), ArtifactError> {
    let initial = std::fs::read(
        SystemEnv
            .var_os("ARM64_FETCH_MEMO_INITIAL_STATE")
            .ok_or(Fault::Snapshot)?,
    )?;
    let expected = std::fs::read(SystemEnv.var_os("ARM64_FETCH_MEMO_EXPECTED").ok_or(Fault::Snapshot)?)?;
    let mut machine = Machine::restore(&initial)?;
    machine.attach_read_only_disk(4096, 4096, 0, &[0])?;
    let before = walks();
    for _ in 0..5_000_000 {
        machine.instruction()?;
    }
    assert_eq!(machine.cpu.retired, 5_000_000);
    assert_eq!(machine.snapshot(), expected);
    eprintln!(
        "synthetic16KiB native:5000000instructions; fullwalks={}",
        walks() - before
    );
    Ok(())
}

#[test]
#[ignore = "operator-requested synthetic fetch full-state corpus capture"]
fn instruction_fetch_memo_collects_synthetic_coherence_states() -> Result<(), ArtifactError> {
    for shift in [12, 14] {
        for mutation in 0..5 {
            let mut m = mapped_machine(shift)?;
            let page = 1_u64 << shift;
            let code = m.base + 4 * page;
            let leaf = m.base + 3 * page;
            let replacement = m.base + 5 * page;
            m.physical_write(code, 4, 0xd503_201f)?;
            m.physical_write(code + 8, 4, 0x1400_0000)?;
            let (opcode, target, value) = match mutation {
                0 => {
                    m.physical_write(replacement + 8, 4, 0xd503_201f)?;
                    (0xf900_0020, leaf, replacement | 0x403)
                }
                1 => (0xf900_0020, m.base + page, 0),
                2 => (0xb900_0020, code + 8, 0xd503_201f),
                3 => (0xd518_2000, code, m.cpu.translation.ttbr[0] + page),
                _ => (0xd518_2040, code, m.cpu.translation.tcr ^ (1 << 7)),
            };
            m.physical_write(leaf + 8, 8, (target & !(page - 1)) | 0x403)?;
            m.physical_write(code + 4, 4, opcode)?;
            m.cpu.write(0, false, value);
            m.cpu.write(1, false, page + (target & (page - 1)));
            retain_fetch_steps(&m, 0, 3)?;
        }
        for depth in 1..=3 {
            for mask in [1, 1 << 10, 1 << 53, 1 << 54, 1 << 59, 1 << 60, 1 << 61, 1 << 62] {
                let mut m = mapped_machine(shift)?;
                m.read_virtual(0, 4, Access::Execute)?;
                let address = m.base + (depth << shift);
                let descriptor = m.physical_read(address, 8)?;
                m.physical_write(address, 8, descriptor ^ mask)?;
                retain_fetch_case(&m, 0)?;
            }
        }
        for change in 0..7 {
            let mut m = mapped_machine(shift)?;
            m.read_virtual(0, 4, Access::Execute)?;
            match change {
                0 => m.cpu.translation.ttbr[0] ^= 0x4000,
                1 => m.cpu.translation.tcr ^= 1,
                2 => m.cpu.translation.tcr ^= 1 << 7,
                3 => m.cpu.translation.mair ^= 0xff,
                4 => m.cpu.sctlr ^= 1 << 19,
                5 => m.cpu.mode = Mode::User,
                _ => m.cpu.pan = true,
            }
            retain_fetch_case(&m, 0)?;
        }
    }
    Ok(())
}

#[test]
fn memo_hit_proven_ram_rereads_current_bytes() -> Result<(), Fault> {
    let mut machine = mapped_machine(12)?;
    machine.read_virtual(0, 4, Access::Execute)?;
    let before = walks();
    machine.physical_write(machine.base + 4 * 4096, 4, 0x1400_0000)?;
    compare_with_fresh_walk(&mut machine, 0, 4)?;
    assert_eq!(machine.read_virtual(0, 4, Access::Execute)?, 0x1400_0000);
    assert_eq!(walks() - before, 1);
    Ok(())
}

#[test]
fn memo_hit_keeps_generic_dispatch_for_gic_bar_and_aperture_edge() -> Result<(), Fault> {
    let mut gic = mapped_machine(12)?;
    let leaf = gic.base + 3 * 4096;
    gic.physical_write(leaf, 8, crate::gic::DISTRIBUTOR | 0x403)?;
    let gic_value = gic.physical_read(crate::gic::DISTRIBUTOR, 4)?;
    assert_eq!(gic.read_virtual(0, 4, Access::Execute)?, gic_value);
    compare_with_fresh_walk(&mut gic, 0, 4)?;
    assert_eq!(gic.read_virtual(0, 4, Access::Execute)?, gic_value);

    let bar = crate::virtio_pci::BAR_WINDOW;
    let mut overlapped = mapped_machine(12)?;
    overlapped.base = bar;
    overlapped.ram.fill(0xee);
    overlapped.attach_read_only_disk(4096, 4096, 0, &[0])?;
    overlapped.configure_gpu(GpuConfig {
        label: "fetch fixture".into(),
        shared_mib: 16,
        max_buffer: 4096,
        threads: [1, 1, 1],
        local_memory: 4096,
        alignment: 4,
        grid: 1,
        binary_libraries: false,
    })?;
    let page = 4096_u64;
    let root = bar + 0x1_0000;
    let middle = root + page;
    let leaf = root + 2 * page;
    overlapped.physical_write(root, 8, middle | 3)?;
    overlapped.physical_write(middle, 8, leaf | 3)?;
    overlapped.physical_write(leaf, 8, bar | 0x403)?;
    overlapped.cpu.translation.ttbr[0] = root;
    overlapped.cpu.translation.tcr = 25;
    overlapped.cpu.translation.mair = 0xff;
    overlapped.cpu.sctlr = 1;
    let config = crate::virtio_pci::ECAM + crate::virtio_pci::GPU_FUNCTION;
    overlapped.physical_write(config + 16, 4, bar)?;
    overlapped.physical_write(config + 4, 2, 6)?;
    let bar_value = overlapped.physical_read(bar, 4)?;
    assert_ne!(bar_value, 0xeeee_eeee);
    assert_eq!(overlapped.read_virtual(0, 4, Access::Execute)?, bar_value);
    let before = walks();
    assert_eq!(overlapped.read_virtual(0, 4, Access::Execute)?, bar_value);
    assert_eq!(walks(), before);

    let edge = crate::rom::DISK_BASE - 0x2_0000;
    let mut aperture = mapped_machine(12)?;
    aperture.base = edge;
    aperture.attach_read_only_disk(8, 4096, 0, &[0])?;
    aperture.ram.fill(0xee);
    let root = edge + 0x1000;
    let middle = edge + 0x2000;
    let leaf = edge + 0x3000;
    let code = crate::rom::DISK_BASE - 4096;
    aperture.physical_write(root, 8, middle | 3)?;
    aperture.physical_write(middle, 8, leaf | 3)?;
    aperture.physical_write(leaf, 8, code | 0x403)?;
    aperture.physical_write(code + 4092, 4, 0xd503_201f)?;
    aperture.cpu.translation.ttbr[0] = root;
    aperture.cpu.translation.tcr = 25;
    aperture.cpu.translation.mair = 0xff;
    aperture.cpu.sctlr = 1;
    aperture.read_virtual(4092, 4, Access::Execute)?;
    aperture.physical_write(code + 4092, 4, 0x1400_0000)?;
    compare_with_fresh_walk(&mut aperture, 4092, 4)?;
    assert_eq!(aperture.read_virtual(4092, 4, Access::Execute)?, 0x1400_0000);
    aperture.physical_write(leaf, 8, crate::rom::DISK_BASE | 0x403)?;
    let rom_value = aperture.physical_read(crate::rom::DISK_BASE, 4)?;
    assert_ne!(rom_value, 0xeeee_eeee);
    let before = walks();
    assert_eq!(aperture.read_virtual(0, 4, Access::Execute)?, rom_value);
    assert_eq!(walks(), before + 1);
    assert_eq!(aperture.read_virtual(0, 4, Access::Execute)?, rom_value);
    assert_eq!(walks(), before + 1);
    Ok(())
}

#[test]
fn mmu_off_fetch_keeps_generic_physical_read() -> Result<(), Fault> {
    let mut machine = mapped_machine(12)?;
    machine.read_virtual(0, 4, Access::Execute)?;
    machine.cpu.sctlr &= !1;
    machine.cpu.pc = machine.base + 4 * 4096;
    let opcode = machine.physical_read(machine.cpu.pc, 4)?;
    assert_eq!(machine.read_virtual(machine.cpu.pc, 4, Access::Execute)?, opcode);
    Ok(())
}
