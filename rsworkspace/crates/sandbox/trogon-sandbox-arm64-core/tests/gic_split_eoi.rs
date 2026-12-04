use trogon_sandbox_arm64_core::{Fault, Machine};

const ENTRY: u64 = 0x4000_1040;
const CAPTURE: u64 = 0x4000_8000;
const DISTRIBUTOR: u64 = 0x0800_0000;
const REDISTRIBUTOR: u64 = 0x080a_0000;
const SGI_FRAME: u64 = 0x080b_0000;
const CTLR_WRITE: u32 = 0xd518_cc80;
const IAR1: u32 = 0xd538_cc00;
const EOIR0: u32 = 0xd518_c820;
const EOIR1: u32 = 0xd518_cc20;
const DIR: u32 = 0xd518_cb20;
const RPR: u32 = 0xd538_cb60;
const AP1R0: u32 = 0xd538_c900;
const AP1R0_WRITE: u32 = 0xd518_c900;
const VIRTUAL_COMPARE: u32 = 0xd51b_e340;
const VIRTUAL_CONTROL: u32 = 0xd51b_e320;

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

fn active(registers: &mut Registers, id: u32) -> Result<bool, Fault> {
    let frame = if id < 32 { SGI_FRAME } else { DISTRIBUTOR };
    let bits = registers.machine.load(frame + 0x300 + u64::from(id / 32) * 4, 4)?;
    Ok(bits & (1 << (id % 32)) != 0)
}

fn acknowledged_timer() -> Result<Registers, Fault> {
    let mut registers = Registers::new()?;
    registers.write(CTLR_WRITE, 2)?;
    registers.configure(27, true, 0x40)?;
    registers.write(VIRTUAL_COMPARE, 0)?;
    registers.write(VIRTUAL_CONTROL, 1)?;
    assert_eq!(registers.read(IAR1)?, 27);
    assert_eq!(registers.read(RPR)?, 0x40);
    assert!(active(&mut registers, 27)?);
    Ok(registers)
}

fn deactivated_timer(asserted: bool) -> Result<Registers, Fault> {
    let mut registers = acknowledged_timer()?;
    if !asserted {
        registers.write(VIRTUAL_CONTROL, 0)?;
    }
    registers.write(DIR, 27)?;
    assert!(!active(&mut registers, 27)?);
    assert_eq!(registers.read(RPR)?, 0x40);
    assert_eq!(registers.read(AP1R0)?, 1 << 8);
    assert_eq!(registers.read(IAR1)?, 1023);
    Ok(registers)
}

fn finish_deactivated(registers: &mut Registers, asserted: bool) -> Result<(), Fault> {
    registers.write(EOIR1, 27)?;
    assert_eq!(registers.read(RPR)?, 255);
    assert_eq!(registers.read(AP1R0)?, 0);
    assert!(!active(registers, 27)?);
    assert_eq!(registers.read(IAR1)?, if asserted { 27 } else { 1023 });
    Ok(())
}

fn nested_priorities() -> Result<Registers, Fault> {
    let mut registers = Registers::new()?;
    registers.write(CTLR_WRITE, 2)?;
    registers.configure(36, true, 0x80)?;
    registers.configure(27, true, 0x40)?;
    registers.pend(36)?;
    assert_eq!(registers.read(IAR1)?, 36);
    registers.pend(27)?;
    assert_eq!(registers.read(IAR1)?, 27);
    assert_eq!(registers.read(RPR)?, 0x40);
    Ok(registers)
}

#[test]
fn dir_before_eoi_drops_cpu_priority_after_the_timer_deasserts() -> Result<(), Fault> {
    let mut registers = deactivated_timer(false)?;
    finish_deactivated(&mut registers, false)
}

#[test]
fn dir_before_eoi_allows_an_asserted_level_timer_to_be_acknowledged_again() -> Result<(), Fault> {
    let mut registers = deactivated_timer(true)?;
    finish_deactivated(&mut registers, true)
}

#[test]
fn snapshot_between_dir_and_eoi_preserves_deasserted_timer_priority_drop() -> Result<(), Fault> {
    let registers = deactivated_timer(false)?;
    let restored = registers.fork()?;
    assert_eq!(registers.machine.snapshot(), restored.machine.snapshot());
    for mut registers in [registers, restored] {
        finish_deactivated(&mut registers, false)?;
    }
    Ok(())
}

#[test]
fn snapshot_between_dir_and_eoi_preserves_asserted_timer_reactivation() -> Result<(), Fault> {
    let registers = deactivated_timer(true)?;
    let restored = registers.fork()?;
    assert_eq!(registers.machine.snapshot(), restored.machine.snapshot());
    for mut registers in [registers, restored] {
        finish_deactivated(&mut registers, true)?;
    }
    Ok(())
}

#[test]
fn normal_split_eoi_then_dir_keeps_deactivation_separate() -> Result<(), Fault> {
    let mut registers = acknowledged_timer()?;
    registers.write(VIRTUAL_CONTROL, 0)?;
    registers.write(EOIR1, 27)?;
    assert_eq!(registers.read(RPR)?, 255);
    assert!(active(&mut registers, 27)?);
    registers.write(DIR, 27)?;
    assert!(!active(&mut registers, 27)?);
    assert_eq!(registers.read(IAR1)?, 1023);
    Ok(())
}

#[test]
fn combined_eoi_still_deactivates_and_ignores_dir() -> Result<(), Fault> {
    let mut registers = acknowledged_timer()?;
    registers.write(CTLR_WRITE, 0)?;
    registers.write(VIRTUAL_CONTROL, 0)?;
    registers.write(DIR, 27)?;
    assert!(active(&mut registers, 27)?);
    assert_eq!(registers.read(RPR)?, 0x40);
    registers.write(EOIR1, 27)?;
    assert!(!active(&mut registers, 27)?);
    assert_eq!(registers.read(RPR)?, 255);
    Ok(())
}

#[test]
fn invalid_special_and_other_group_eoi_leave_priority_unchanged() -> Result<(), Fault> {
    let mut registers = acknowledged_timer()?;
    registers.write(VIRTUAL_CONTROL, 0)?;
    for id in [128, 1020, 1021, 1022, 1023, 0xff_ffff] {
        registers.write(EOIR1, id)?;
        assert_eq!(registers.read(RPR)?, 0x40);
        assert_eq!(registers.read(AP1R0)?, 1 << 8);
        assert!(active(&mut registers, 27)?);
    }
    registers.write(EOIR0, 27)?;
    assert_eq!(registers.read(RPR)?, 0x40);
    assert_eq!(registers.read(AP1R0)?, 1 << 8);
    Ok(())
}

#[test]
fn empty_cpu_priority_cannot_underflow_or_deactivate_in_split_mode() -> Result<(), Fault> {
    let mut registers = acknowledged_timer()?;
    registers.write(VIRTUAL_CONTROL, 0)?;
    registers.write(AP1R0_WRITE, 0)?;
    registers.write(EOIR1, 27)?;
    assert_eq!(registers.read(RPR)?, 255);
    assert_eq!(registers.read(AP1R0)?, 0);
    assert!(active(&mut registers, 27)?);
    Ok(())
}

#[test]
fn unpredictable_duplicate_eoi_remains_a_bounded_snapshot_state() -> Result<(), Fault> {
    let mut registers = nested_priorities()?;
    registers.write(EOIR1, 27)?;
    assert_eq!(registers.read(RPR)?, 0x80);
    registers.write(EOIR1, 27)?;
    let restored = registers.fork()?;
    assert_eq!(registers.machine.snapshot(), restored.machine.snapshot());
    Ok(())
}

#[test]
fn unpredictable_wrong_priority_eoi_remains_a_bounded_snapshot_state() -> Result<(), Fault> {
    let mut registers = nested_priorities()?;
    registers.write(EOIR1, 36)?;
    let restored = registers.fork()?;
    assert_eq!(registers.machine.snapshot(), restored.machine.snapshot());
    Ok(())
}

#[test]
fn unpredictable_inactive_eoi_remains_a_bounded_snapshot_state() -> Result<(), Fault> {
    let mut registers = acknowledged_timer()?;
    registers.configure(36, true, 0x80)?;
    registers.write(EOIR1, 36)?;
    let restored = registers.fork()?;
    assert_eq!(registers.machine.snapshot(), restored.machine.snapshot());
    Ok(())
}

#[test]
fn priority_write_preserves_existing_active_priority_and_normal_eoi() -> Result<(), Fault> {
    let mut registers = acknowledged_timer()?;
    registers.write(VIRTUAL_CONTROL, 0)?;
    registers.machine.store(SGI_FRAME + 0x400 + 27, 1, 0x80)?;
    assert_eq!(registers.read(RPR)?, 0x40);
    registers.write(EOIR1, 27)?;
    assert_eq!(registers.read(RPR)?, 255);
    Ok(())
}

#[test]
fn priority_write_after_dir_does_not_lose_a_valid_cpu_priority_drop() -> Result<(), Fault> {
    let mut registers = deactivated_timer(false)?;
    registers.machine.store(SGI_FRAME + 0x400 + 27, 1, 0x80)?;
    assert_eq!(registers.read(RPR)?, 0x40);
    registers.write(EOIR1, 27)?;
    assert_eq!(registers.read(RPR)?, 255);
    Ok(())
}
