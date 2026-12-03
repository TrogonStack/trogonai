use trogon_sandbox_arm64_core::{Fault, Machine};

const ENTRY: u64 = 0x4000_1040;
const CAPTURE: u64 = 0x4000_8000;
const DISTRIBUTOR: u64 = 0x0800_0000;
const REDISTRIBUTOR: u64 = 0x080a_0000;
const SGI_FRAME: u64 = 0x080b_0000;
const BPR0_READ: u32 = 0xd538_c860;
const BPR0_WRITE: u32 = 0xd518_c860;
const BPR1_READ: u32 = 0xd538_cc60;
const BPR1_WRITE: u32 = 0xd518_cc60;
const CTLR_READ: u32 = 0xd538_cc80;
const CTLR_WRITE: u32 = 0xd518_cc80;
const IAR0: u32 = 0xd538_c800;
const IAR1: u32 = 0xd538_cc00;
const EOIR0: u32 = 0xd518_c820;
const EOIR1: u32 = 0xd518_cc20;
const RPR: u32 = 0xd538_cb60;

struct Registers {
    machine: Machine,
    cursor: u64,
}

impl Registers {
    fn new() -> Result<Self, Fault> {
        let mut image = vec![0_u8; 64];
        image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
        image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
        image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
        image[56..60].copy_from_slice(b"ARM\x64");
        let mut machine = Machine::boot(&image, 1)?;
        machine.instruction()?;
        let mut registers = Self { machine, cursor: ENTRY };
        registers.set_register(20, CAPTURE)?;
        registers.machine.store(REDISTRIBUTOR + 0x14, 4, 0)?;
        registers.machine.store(DISTRIBUTOR, 4, 3)?;
        registers.write(0xd518_4600, 255)?;
        registers.write(0xd518_ccc0, 1)?;
        registers.write(0xd518_cce0, 1)?;
        Ok(registers)
    }

    fn instruction(&mut self, op: u32) -> Result<(), Fault> {
        self.machine.store(self.cursor, 4, u64::from(op))?;
        self.machine.instruction()?;
        self.cursor += 4;
        Ok(())
    }

    fn set_register(&mut self, register: u32, value: u64) -> Result<(), Fault> {
        for half in 0..4 {
            let operation = if half == 0 { 0xd280_0000 } else { 0xf280_0000 };
            self.instruction(operation | (half << 21) | (((value >> (16 * half)) as u32 & 65535) << 5) | register)?;
        }
        Ok(())
    }

    fn write(&mut self, register: u32, value: u64) -> Result<(), Fault> {
        self.set_register(0, value)?;
        self.instruction(register)
    }

    fn read(&mut self, register: u32) -> Result<u64, Fault> {
        self.instruction(register)?;
        self.instruction(0xf900_0280)?;
        self.machine.load(CAPTURE, 8)
    }

    fn configure(&mut self, id: u32, group1: bool, priority: u8) -> Result<(), Fault> {
        let frame = if id < 32 { SGI_FRAME } else { DISTRIBUTOR };
        let bank = u64::from(id / 32) * 4;
        self.machine
            .store(frame + 0x80 + bank, 4, u64::from(group1) << (id % 32))?;
        self.machine.store(frame + 0x100 + bank, 4, 1 << (id % 32))?;
        self.machine
            .store(frame + 0x400 + u64::from(id), 1, u64::from(priority))
    }

    fn pend(&mut self, id: u32) -> Result<(), Fault> {
        let frame = if id < 32 { SGI_FRAME } else { DISTRIBUTOR };
        self.machine
            .store(frame + 0x200 + u64::from(id / 32) * 4, 4, 1 << (id % 32))
    }

    fn fork(&self) -> Result<Self, Fault> {
        Ok(Self {
            machine: Machine::restore(&self.machine.snapshot())?,
            cursor: self.cursor,
        })
    }
}

fn preemption(registers: &mut Registers, group1: bool, allowed: bool) -> Result<(), Fault> {
    let (iar, eoir) = if group1 { (IAR1, EOIR1) } else { (IAR0, EOIR0) };
    registers.configure(36, group1, 0x48)?;
    registers.configure(27, group1, 0x40)?;
    registers.pend(36)?;
    assert_eq!(registers.read(iar)?, 36);
    registers.pend(27)?;
    assert_eq!(registers.read(iar)?, if allowed { 27 } else { 1023 });
    if allowed {
        registers.write(eoir, 27)?;
        assert_eq!(registers.read(RPR)?, 0x48);
        registers.write(eoir, 36)?;
    } else {
        registers.write(eoir, 36)?;
        assert_eq!(registers.read(iar)?, 27);
        registers.write(eoir, 27)?;
    }
    assert_eq!(registers.read(RPR)?, 255);
    Ok(())
}

#[test]
fn binary_point_scope_remains_one_nonsecure_state_without_el2_or_el3() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    assert_eq!(registers.read(0xd538_0400)? & 0xff00, 0);
    assert_ne!(registers.machine.load(DISTRIBUTOR, 4)? & (1 << 6), 0);
    assert_eq!((registers.read(CTLR_READ)? >> 8) & 7, 4);
    Ok(())
}

#[test]
fn nonsecure_group_one_binary_point_has_its_own_minimum() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    for requested in 0..=7 {
        registers.write(BPR0_WRITE, requested)?;
        registers.write(BPR1_WRITE, requested)?;
        assert_eq!(registers.read(BPR0_READ)?, requested.max(2));
        assert_eq!(registers.read(BPR1_READ)?, requested.max(3));
    }
    Ok(())
}

#[test]
fn common_binary_point_read_is_saturated_and_group_one_writes_are_ignored() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    registers.write(BPR1_WRITE, 5)?;
    registers.write(CTLR_WRITE, 1)?;
    for group_zero in 2..=7 {
        registers.write(BPR0_WRITE, group_zero)?;
        assert_eq!(registers.read(BPR1_READ)?, (group_zero + 1).min(7));
        registers.write(BPR1_WRITE, 7)?;
        assert_eq!(registers.read(BPR0_READ)?, group_zero);
    }
    registers.write(CTLR_WRITE, 0)?;
    assert_eq!(registers.read(BPR1_READ)?, 5);
    Ok(())
}

#[test]
fn separate_group_one_binary_point_keeps_bit_three_for_preemption() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    registers.write(BPR0_WRITE, 7)?;
    registers.write(BPR1_WRITE, 3)?;
    preemption(&mut registers, true, true)
}

#[test]
fn separate_group_one_binary_point_can_group_bit_three() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    registers.write(BPR0_WRITE, 2)?;
    registers.write(BPR1_WRITE, 4)?;
    preemption(&mut registers, true, false)
}

#[test]
fn group_zero_binary_point_keeps_its_existing_partition() -> Result<(), Fault> {
    for (group_zero, allowed) in [(2, true), (3, false)] {
        let mut registers = Registers::new()?;
        registers.write(BPR0_WRITE, group_zero)?;
        registers.write(BPR1_WRITE, 7)?;
        preemption(&mut registers, false, allowed)?;
    }
    Ok(())
}

#[test]
fn common_binary_point_uses_group_zero_partition_for_group_one() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    registers.write(BPR0_WRITE, 2)?;
    registers.write(BPR1_WRITE, 7)?;
    registers.write(CTLR_WRITE, 1)?;
    preemption(&mut registers, true, true)
}

#[test]
fn snapshot_preserves_active_group_one_binary_point_preemption() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    registers.write(BPR1_WRITE, 3)?;
    registers.configure(36, true, 0x48)?;
    registers.configure(27, true, 0x40)?;
    registers.pend(36)?;
    assert_eq!(registers.read(IAR1)?, 36);
    let restored = registers.fork()?;
    for mut registers in [registers, restored] {
        registers.pend(27)?;
        assert_eq!(registers.read(IAR1)?, 27);
        registers.write(EOIR1, 27)?;
        assert_eq!(registers.read(RPR)?, 0x48);
        registers.write(EOIR1, 36)?;
        assert_eq!(registers.read(RPR)?, 255);
    }
    Ok(())
}

#[test]
fn default_group_one_minimum_survives_snapshot_without_a_register_write() -> Result<(), Fault> {
    let registers = Registers::new()?;
    let restored = registers.fork()?;
    for mut registers in [registers, restored] {
        assert_eq!(registers.read(BPR1_READ)?, 3);
    }
    Ok(())
}

#[test]
fn snapshot_preserves_an_existing_active_priority_until_its_eoi() -> Result<(), Fault> {
    let mut registers = Registers::new()?;
    registers.write(BPR1_WRITE, 3)?;
    registers.configure(36, true, 0x48)?;
    registers.configure(27, true, 0x40)?;
    registers.pend(36)?;
    assert_eq!(registers.read(IAR1)?, 36);
    registers.write(0xd518_c900, 1 << 8)?;
    assert_eq!(registers.read(RPR)?, 0x40);
    let restored = registers.fork()?;
    assert_eq!(registers.machine.snapshot(), restored.machine.snapshot());
    for mut registers in [registers, restored] {
        assert_eq!(registers.read(RPR)?, 0x40);
        registers.pend(27)?;
        assert_eq!(registers.read(IAR1)?, 1023);
        registers.write(EOIR1, 36)?;
        assert_eq!(registers.read(RPR)?, 255);
        assert_eq!(registers.read(IAR1)?, 27);
        registers.write(EOIR1, 27)?;
        assert_eq!(registers.read(RPR)?, 255);
    }
    Ok(())
}
