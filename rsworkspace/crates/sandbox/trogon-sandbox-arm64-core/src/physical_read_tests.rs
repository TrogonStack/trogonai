use super::*;
use std::cell::Cell;

thread_local! {
    static DEVICE_DISPATCHES: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn record_device_dispatch() {
    DEVICE_DISPATCHES.with(|count| count.set(count.get() + 1));
}

fn dispatches() -> usize {
    DEVICE_DISPATCHES.with(Cell::get)
}

fn machine() -> Result<Machine, Fault> {
    let mut image = vec![0; 68];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    image[64..68].copy_from_slice(&0xd503_201f_u32.to_le_bytes());
    Machine::boot(&image, 1)
}

fn normal_ram() -> Result<Machine, Fault> {
    let mut m = machine()?;
    let root = m.base + 0x8000;
    m.physical_write(root + 8, 8, m.base | 0x401)?;
    m.cpu.translation.ttbr[0] = root;
    m.cpu.translation.tcr = 25;
    m.cpu.translation.mair = 0xff;
    m.cpu.sctlr = 1;
    Ok(m)
}

fn expected(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .enumerate()
        .fold(0, |word, (i, byte)| word | (u64::from(*byte) << (8 * i)))
}

#[test]
fn public_ram_reads_cover_all_widths_alignment_and_checked_end_faults() -> Result<(), Fault> {
    let mut m = normal_ram()?;
    for (i, byte) in m.ram[0x10000..0x10100].iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(73).wrapping_add(0x81);
    }
    let end = m.base + m.ram.len() as u64;
    let len = m.ram.len();
    m.ram[len - 16..].copy_from_slice(&[
        0xfd, 0x31, 0x9a, 0x75, 0xe4, 0x12, 0x86, 0xab, 0xcd, 0x29, 0x58, 0xef, 0x93, 0x04, 0x67, 0xba,
    ]);
    let before = m.snapshot();
    for count in [1, 2, 4, 8] {
        for offset in 0..64 {
            let value = expected(&m.ram[0x10000 + offset..0x10000 + offset + count]);
            assert_eq!(m.load(m.base + 0x10000 + offset as u64, count)?, value);
        }
        let value = expected(&m.ram[len - count..]);
        assert_eq!(m.load(end - count as u64, count)?, value);
        for address in [end, end - count as u64 + 1] {
            let result = m.load(address, count);
            assert!(matches!(result, Err(Fault::Address(a)) if a == end), "{result:?}");
        }
    }
    assert_eq!(m.snapshot(), before);
    Ok(())
}

#[test]
fn public_ram_and_instruction_reads_do_not_enter_device_dispatch() -> Result<(), Fault> {
    let mut m = normal_ram()?;
    let code = m.base + 0x18000;
    m.physical_write(code, 4, 0xd503_201f)?;
    m.physical_write(code + 4, 4, 0x17ff_ffff)?;
    m.cpu.pc = code;
    let before = dispatches();
    for _ in 0..32 {
        assert_eq!(m.load(m.base + 0x10000, 8)?, 0);
        m.instruction()?;
    }
    assert_eq!(m.cpu.retired, 32);
    assert_eq!(
        dispatches() - before,
        0,
        "ordinary RAM and page-table/instruction reads entered device routing"
    );
    Ok(())
}

#[test]
fn rejected_widths_precede_all_device_or_ram_work() -> Result<(), Fault> {
    let mut m = machine()?;
    m.console_input(b"Q");
    let snapshot = m.snapshot();
    let before = dispatches();
    for count in [0, 3, 5, 7, 9, usize::MAX] {
        for address in [
            m.base,
            UART,
            gic::DISTRIBUTOR,
            virtio_pci::ECAM,
            rom::DISK_BASE,
            u64::MAX,
        ] {
            assert!(matches!(m.physical_read(address, count), Err(Fault::Address(a)) if a == address));
            assert!(matches!(m.load(address, count), Err(Fault::Address(a)) if a == address));
        }
    }
    assert_eq!(dispatches(), before);
    assert_eq!(m.snapshot(), snapshot);
    assert_eq!(m.load(UART, 1)?, u64::from(b'Q'));
    Ok(())
}

#[test]
fn start_address_guard_preserves_crossing_boundaries_and_ram_errors() -> Result<(), Fault> {
    let begin = virtio_pci::BAR_WINDOW + virtio_pci::BAR_WINDOW_BYTES;
    for boundary in [begin, rom::DISK_BASE] {
        let mut m = machine()?;
        m.base = boundary - 16;
        m.attach_read_only_disk(8, 4096, 0, &[0])?;
        for (i, byte) in m.ram[..32].iter_mut().enumerate() {
            *byte = 0x80 + i as u8;
        }
        for count in [1, 2, 4, 8] {
            for offset in [8, 15, 16] {
                let address = m.base + offset as u64;
                let value = if boundary == rom::DISK_BASE && offset == 16 {
                    0
                } else {
                    expected(&m.ram[offset..offset + count])
                };
                assert_eq!(
                    m.physical_read(address, count)?,
                    value,
                    "boundary={boundary:x} offset={offset} count={count}"
                );
            }
        }
    }
    let mut m = machine()?;
    for base in [begin, begin + 1, rom::DISK_BASE - 16] {
        m.base = base;
        for (address, count) in [(base - 1, 1), (base + m.ram.len() as u64 - 1, 8), (u64::MAX, 8)] {
            assert!(matches!(m.physical_read(address, count), Err(Fault::Address(a)) if a == address));
        }
    }
    Ok(())
}

#[test]
fn gic_uart_and_rom_keep_priority_over_aliased_ram() -> Result<(), Fault> {
    let mut m = machine()?;
    m.ram.fill(0xee);
    m.base = gic::DISTRIBUTOR;
    assert_eq!(m.load(gic::DISTRIBUTOR + 4, 4)?, 3);
    m.base = gic::REDISTRIBUTOR;
    assert_eq!(m.load(gic::REDISTRIBUTOR + 8, 8)?, 16);
    m.base = UART;
    m.console_input(b"AZ");
    assert_eq!(m.load(UART, 1)?, u64::from(b'A'));
    assert!(matches!(m.physical_read(UART, 8), Err(Fault::Address(UART))));
    assert_eq!(m.load(UART, 1)?, u64::from(b'Z'));
    m.base = rom::DISK_BASE;
    m.attach_read_only_disk(8, 4096, 0, &[0])?;
    assert_eq!(m.load(rom::DISK_BASE, 8)?, 0);
    assert!(matches!(m.physical_read(rom::DISK_BASE + 7, 2), Err(Fault::Device)));
    assert_eq!(m.load(rom::DISK_BASE + 8, 8)?, 0xeeee_eeee_eeee_eeee);
    Ok(())
}

#[test]
fn ecam_and_virtio_isr_keep_priority_side_effects_and_alias_conflict_refusal() -> Result<(), Fault> {
    let mut m = machine()?;
    m.attach_read_only_disk(4096, 4096, 0, &[0])?;
    m.ram.fill(0xee);
    m.base = virtio_pci::ECAM;
    assert_eq!(m.load(virtio_pci::ECAM + virtio_pci::BLOCK_FUNCTION, 2)?, 0x1af4);
    let config = virtio_pci::ECAM + virtio_pci::NET_FUNCTION;
    let bar = virtio_pci::BAR_WINDOW + virtio_pci::BAR_WINDOW_BYTES - 0x4000;
    m.physical_write(config + 16, 4, bar)?;
    m.physical_write(config + 4, 2, 6)?;
    m.base = bar;
    for (offset, count, value) in [
        (20, 1, 3),
        (8, 4, 1),
        (12, 4, 1),
        (8, 4, 0),
        (12, 4, 0x10020),
        (20, 1, 11),
        (20, 1, 15),
    ] {
        m.physical_write(bar + offset, count, value)?;
    }
    m.set_network_link(true);
    assert_eq!(m.load(gic::DISTRIBUTOR + 0x204, 4)? & (1 << 5), 1 << 5);
    let block = virtio_pci::ECAM + virtio_pci::BLOCK_FUNCTION;
    m.physical_write(block + 16, 4, bar)?;
    m.physical_write(block + 4, 2, 6)?;
    assert!(matches!(m.load(bar + 0x2000, 1), Err(Fault::Device)));
    m.physical_write(block + 4, 2, 0)?;
    assert!(matches!(m.physical_read(bar + 0x2000, 3), Err(Fault::Address(a)) if a == bar + 0x2000));
    assert_eq!(m.load(bar + 0x2000, 1)?, 2);
    assert_eq!(m.load(bar + 0x2000, 1)?, 0);
    assert_eq!(m.load(gic::DISTRIBUTOR + 0x204, 4)? & (1 << 5), 0);
    assert_eq!(m.physical_read(bar + 0x3fff, 2)?, 0xeeee);
    assert_eq!(m.physical_read(bar + 0x4000, 8)?, 0xeeee_eeee_eeee_eeee);
    Ok(())
}

#[test]
fn gpu_bar_and_shared_memory_keep_priority_over_aliased_ram() -> Result<(), Fault> {
    let mut m = machine()?;
    m.attach_read_only_disk(4096, 4096, 0, &[0])?;
    m.configure_gpu(GpuConfig {
        label: "read fixture".into(),
        shared_mib: 16,
        max_buffer: 4096,
        threads: [1, 1, 1],
        local_memory: 4096,
        alignment: 4,
        grid: 1,
        binary_libraries: false,
    })?;
    let config = virtio_pci::ECAM + virtio_pci::GPU_FUNCTION;
    let shared = 0x80_0000_0000;
    m.physical_write(config + 0x20, 8, shared)?;
    m.physical_write(config + 16, 4, virtio_pci::BAR_WINDOW)?;
    m.physical_write(config + 4, 2, 6)?;
    let bytes = m.gpu_shared_memory_mut().ok_or(Fault::Device)?;
    bytes[..8].fill(0x5a);
    m.ram.fill(0xee);
    m.base = shared;
    assert_eq!(m.load(shared, 8)?, 0x5a5a_5a5a_5a5a_5a5a);
    m.base = virtio_pci::BAR_WINDOW;
    assert_eq!(m.load(m.base + 0x3000, 4)?, 0x4b4d_544c);
    Ok(())
}
