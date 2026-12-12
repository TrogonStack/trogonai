use super::*;

const RAM_BASE: u64 = 0x4000_0000;
const DESC: usize = 0x100;
const AVAIL: usize = 0x200;
const USED: usize = 0x300;
const HEADER: usize = 0x400;
const DATA: usize = 0x500;
const STATUS: usize = 0x800;

fn descriptor(ram: &mut [u8], index: usize, target: usize, length: u32, flags: u16, next: u16) {
    let entry = &mut ram[DESC + index * 16..DESC + (index + 1) * 16];
    entry[..8].copy_from_slice(&(RAM_BASE + target as u64).to_le_bytes());
    entry[8..12].copy_from_slice(&length.to_le_bytes());
    entry[12..14].copy_from_slice(&flags.to_le_bytes());
    entry[14..].copy_from_slice(&next.to_le_bytes());
}

fn submit(block: &mut BlockDevice, ram: &mut [u8], disk: &mut Rom, op: u32, sector: u64) -> u8 {
    ram[HEADER..HEADER + 4].copy_from_slice(&op.to_le_bytes());
    ram[HEADER + 8..HEADER + 16].copy_from_slice(&sector.to_le_bytes());
    descriptor(ram, 0, HEADER, 16, 1, if op == 4 { 2 } else { 1 });
    descriptor(ram, 1, DATA, 512, if op == 0 { 3 } else { 1 }, 2);
    descriptor(ram, 2, STATUS, 1, 2, 0);
    ram[STATUS] = 255;
    let next = block.pci.queues[0].consumed.wrapping_add(1);
    ram[AVAIL + 2..AVAIL + 4].copy_from_slice(&next.to_le_bytes());
    block.notify(RAM_BASE, ram, disk);
    assert_eq!(&ram[USED + 2..USED + 4], &next.to_le_bytes());
    assert!(block.irq_asserted());
    assert_eq!(block.bar_read(0x2000, 1), 1);
    assert!(!block.irq_asserted());
    ram[STATUS]
}

#[test]
fn split_ring_persists_only_guest_writes_and_refuses_sectors_past_capacity() -> Result<(), Fault> {
    let mut rom = Rom::new(1024, 4096, 0, &[0])?;
    let mut b = BlockDevice::default();
    b.bind_capacity(rom.size)?;
    let mut ram = vec![0; 4096];
    b.pci_write((1 << 15) + 4, 2, 6);
    for (off, size, value) in [
        (20, 1, 3),
        (8, 4, 1),
        (12, 4, 1),
        (8, 4, 0),
        (12, 4, 1 << 9),
        (20, 1, 11),
        (24, 2, 8),
        (32, 8, RAM_BASE + DESC as u64),
        (40, 8, RAM_BASE + AVAIL as u64),
        (48, 8, RAM_BASE + USED as u64),
        (28, 2, 1),
        (20, 1, 15),
    ] {
        b.bar_write(off, size, value, RAM_BASE, &mut ram, &mut rom);
    }
    assert_eq!(b.bar_read(0x3000, 8), 2);
    assert_eq!(submit(&mut b, &mut ram, &mut rom, 0, 1), 0);
    assert_eq!(ram[DATA], 0);
    ram[DATA..DATA + 512].fill(b'A');
    assert_eq!(submit(&mut b, &mut ram, &mut rom, 1, 1), 0);
    assert_eq!(submit(&mut b, &mut ram, &mut rom, 4, 0), 0);
    assert_eq!(rom.byte(512)?, 0);
    let mut fork = BlockDevice::restore(&b.snapshot())?;
    fork.validate_ram(RAM_BASE, ram.len())?;
    fork.bind_capacity(1024)?;
    assert!(fork.bind_capacity(1536).is_err());
    let mut fork_ram = ram.clone();
    ram[DATA..DATA + 512].fill(b'B');
    assert_eq!(submit(&mut b, &mut ram, &mut rom, 1, 1), 0);
    assert_eq!(submit(&mut b, &mut ram, &mut rom, 1, 2), 1);
    assert_eq!(submit(&mut b, &mut ram, &mut rom, 0, 1), 0);
    assert_eq!(ram[DATA], b'B');
    fork_ram[DATA..DATA + 512].fill(0);
    assert_eq!(submit(&mut fork, &mut fork_ram, &mut rom, 0, 1), 0);
    assert!(fork_ram[DATA..DATA + 512].iter().all(|b| *b == b'A'));
    // A modern driver can split header bytes and place the completion byte after the data.
    ram[HEADER..HEADER + 4].copy_from_slice(&0u32.to_le_bytes());
    ram[HEADER + 8..HEADER + 16].copy_from_slice(&1u64.to_le_bytes());
    descriptor(&mut ram, 0, HEADER, 8, 1, 1);
    descriptor(&mut ram, 1, HEADER + 8, 8, 1, 2);
    descriptor(&mut ram, 2, DATA, 513, 2, 0);
    ram[DATA..DATA + 513].fill(255);
    let next = b.pci.queues[0].consumed.wrapping_add(1);
    ram[AVAIL + 2..AVAIL + 4].copy_from_slice(&next.to_le_bytes());
    b.notify(RAM_BASE, &mut ram, &mut rom);
    assert_eq!(&ram[USED + 2..USED + 4], &next.to_le_bytes());
    assert!(ram[DATA..DATA + 512].iter().all(|v| *v == b'B'));
    assert_eq!(ram[DATA + 512], 0);
    Ok(())
}
