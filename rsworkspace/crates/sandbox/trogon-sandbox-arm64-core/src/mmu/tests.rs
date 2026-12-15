use super::*;
use crate::cpu::Cpu;

fn test_machine() -> Machine {
    Machine {
        cpu: Cpu::default(),
        base: 0,
        ram: vec![0; 1 << 20],
        instruction_memo: Default::default(),
        input: Default::default(),
        output: Vec::new(),
        disk: None,
        block: Default::default(),
        net: Default::default(),
        gpu: None,
        gic: Default::default(),
        uart: Default::default(),
        board_clock: Default::default(),
        clone_gate: Default::default(),
    }
}

#[test]
fn page_tables_translate_reads_writes_and_instruction_fetches() -> Result<(), Fault> {
    for (page_shift, tg) in [(12, 0), (14, 2)] {
        let mut machine = test_machine();
        let page = 1u64 << page_shift;
        let root = page;
        let middle = 2 * page;
        let leaf = 3 * page;
        let first = 4 * page;
        let second = 5 * page;
        machine.store(root, 8, middle | 3)?;
        machine.store(middle, 8, leaf | 3)?;
        machine.store(leaf, 8, first | 0x403)?;
        machine.store(leaf + 8, 8, second | 0x403)?;
        machine.store(first + 64, 4, 0xd503_201f)?;
        machine.cpu.translation.ttbr[0] = root;
        machine.cpu.translation.tcr = 25 | (tg << 14);
        machine.cpu.translation.mair = 0xff;
        machine.cpu.sctlr = 1;
        machine.cpu.pc = 64;
        machine.instruction()?;
        assert_eq!(machine.cpu.pc, 68);
        machine.store(page - 2, 4, 0x1234_5678)?;
        assert_eq!(machine.load(page - 2, 4)?, 0x1234_5678);
        assert_eq!(machine.physical_read(first + page - 2, 2)?, 0x5678);
        assert_eq!(machine.physical_read(second, 2)?, 0x1234);
        machine.physical_write(leaf, 8, first | 0x443)?;
        machine.cpu.pan = true;
        assert!(matches!(machine.load(0, 8), Err(Fault::Translation { fsc: 15, .. })));
        assert!(machine.store(0, 8, 10).is_err());
        assert!(matches!(
            machine.read_virtual(64, 4, Access::Execute),
            Err(Fault::Translation { fsc: 15, .. })
        ));
        machine.physical_write(leaf, 8, first | 0x4c3)?;
        assert_eq!(machine.read_virtual(64, 4, Access::Execute)?, 0xd503_201f);
        machine.cpu.mode = crate::processor_mode::Mode::User;
        assert!(machine.load(0, 8).is_ok());
        assert!(machine.store(0, 8, 10).is_err());
        machine.physical_write(leaf, 8, first | (1 << 54) | 0x4c3)?;
        assert!(machine.read_virtual(64, 4, Access::Execute).is_err());
        machine.cpu.mode = crate::processor_mode::Mode::KernelHandler;
        machine.physical_write(middle, 8, leaf | (1 << 61) | 3)?;
        assert!(machine.load(0, 8).is_ok());
        machine.cpu.pan = false;
        machine.physical_write(leaf, 8, first | 0x483)?;
        assert!(matches!(
            machine.store(0, 1, 1),
            Err(Fault::Translation {
                fsc: 15,
                access: Access::Write,
                ..
            })
        ));
    }
    Ok(())
}

#[test]
fn unprivileged_scalar_transfers_apply_user_page_permissions_at_el1() -> Result<(), Fault> {
    let mut m = test_machine();
    let code = 0x4000;
    let data = 0x8000;
    m.store(0x1000, 8, 0x2003)?;
    m.store(0x2000, 8, 0x3003)?;
    m.store(0x3000, 8, code | 0x403)?;
    m.store(0x3008, 8, data | 0x443)?;
    m.store(0x3010, 8, 0xa403)?;
    m.cpu.translation.ttbr[0] = 0x1000;
    m.cpu.translation.tcr = 25;
    m.cpu.translation.mair = 0xff;
    m.cpu.sctlr = 1;
    m.cpu.pan = true;
    m.cpu.regs[5] = 0x1010;
    m.cpu.regs[3] = 0xfedc_ba98_8000_ff82;
    for (bytes, disp, store, load) in [
        (1, 2, 0x381fe8a3, 0x385fe8a4),
        (2, 4, 0x781fc8a3, 0x785fc8a4),
        (4, 8, 0xb81f88a3, 0xb85f88a4),
        (8, 16, 0xf81f08a3, 0xf85f08a4),
    ] {
        m.cpu.pc = 0;
        m.physical_write(code, 4, store)?;
        m.physical_write(code + 4, 4, load)?;
        m.instruction()?;
        m.instruction()?;
        assert_eq!(m.cpu.pc, 8);
        let value = m.cpu.regs[3] & (u64::MAX >> (64 - bytes * 8));
        assert_eq!(m.physical_read(data + 16 - disp, bytes)?, value);
        assert_eq!(m.cpu.regs[4], value);
        assert_eq!(m.cpu.regs[5], 0x1010);
    }
    for (op, expected) in [
        (0x389fe8a4, 0xffff_ffff_ffff_ff82),
        (0x38dfe8a4, 0xffff_ff82),
        (0x789fc8a4, 0xffff_ffff_ffff_ff82),
        (0x78dfc8a4, 0xffff_ff82),
        (0xb89f88a4, 0xffff_ffff_8000_ff82),
    ] {
        m.cpu.pc = 0;
        m.physical_write(code, 4, op)?;
        m.instruction()?;
        assert_eq!(m.cpu.regs[4], expected);
    }
    for (entry, op, base, fault_address, write) in [
        (data | 0x403, 0xf85f08a4, 0x1010, 0x1000, false),
        (data | 0x4c3, 0xf81f08a3, 0x1010, 0x1000, true),
        (data | 0x443, 0xf81f08a3, 0x200c, 0x2000, true),
        (data | 0x443, 0xf85f08a4, 0x200c, 0x2000, false),
    ] {
        m.physical_write(0x3008, 8, entry)?;
        m.physical_write(data, 8, 0x1122)?;
        m.physical_write(data + 4092, 4, 0x1234)?;
        m.physical_write(code, 4, op)?;
        m.cpu.regs[5] = base;
        m.cpu.regs[4] = 0x55;
        m.cpu.pc = 0;
        m.cpu.pan = false;
        m.instruction()?;
        assert_eq!(m.cpu.elr, 0);
        assert_eq!(m.cpu.far, fault_address);
        assert_eq!(m.cpu.esr, (0x25 << 26) | (1 << 25) | (u64::from(write) << 6) | 15);
        assert_eq!(m.cpu.regs[4], 0x55);
        assert_eq!(m.physical_read(data, 8)?, 0x1122);
        assert_eq!(
            m.physical_read(data + 4092, 4)?,
            if write && base == 0x200c { 0x8000_ff82 } else { 0x1234 }
        );
    }
    Ok(())
}
