use super::*;
use crate::privilege::Mode;

fn machine() -> Machine {
    Machine {
        cpu: Default::default(),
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
    }
}

fn four_level_walk(first_unreadable: u8) -> Result<Machine, Fault> {
    assert!(first_unreadable <= 3);
    let mut m = machine();
    let outside_ram = m.ram.len() as u64;
    for level in 0..first_unreadable {
        let table = (u64::from(level) + 1) * 4096;
        let next = if level + 1 == first_unreadable {
            outside_ram
        } else {
            table + 4096
        };
        m.store(table, 8, next | 3)?;
    }
    m.cpu.translation.ttbr[0] = if first_unreadable == 0 { outside_ram } else { 4096 };
    m.cpu.translation.tcr = 16;
    m.cpu.translation.mair = 0xff;
    m.cpu.sctlr = 1;
    m.cpu.mode = Mode::User;
    m.cpu.daif = 15;
    m.cpu.pc = 0;
    m.cpu.vbar = 0x8000;
    Ok(m)
}

fn check_data(level: u8, access: Access) -> Result<(), Fault> {
    let mut m = four_level_walk(level)?;
    let result = if access == Access::Read {
        m.load(0, 8)
    } else {
        m.store(0, 8, 0).map(|()| 0)
    };
    let classification = match result {
        Err(Fault::Translation { access, fsc, .. }) => Some((access, fsc)),
        _ => None,
    };
    assert_eq!(
        classification,
        Some((access, 0x14 + level)),
        "table-walk external abort at level {level}"
    );
    Ok(())
}

fn check_instruction(level: u8) -> Result<(), Fault> {
    let mut m = four_level_walk(level)?;
    m.instruction()?;
    assert_eq!(m.cpu.esr >> 26, 0x20);
    assert_eq!(
        m.cpu.esr & 63,
        u64::from(0x14 + level),
        "instruction table-walk external abort at level {level}"
    );
    assert!(m.cpu.mode == Mode::KernelHandler);
    assert_eq!(m.cpu.retired, 0);
    Ok(())
}

macro_rules! cases {
    ($read:ident, $write:ident, $fetch:ident, $level:literal) => {
        #[test]
        fn $read() -> Result<(), Fault> {
            check_data($level, Access::Read)
        }
        #[test]
        fn $write() -> Result<(), Fault> {
            check_data($level, Access::Write)
        }
        #[test]
        fn $fetch() -> Result<(), Fault> {
            check_instruction($level)
        }
    };
}

cases!(
    external_walk_read_level0,
    external_walk_write_level0,
    external_walk_fetch_level0,
    0
);
cases!(
    external_walk_read_level1,
    external_walk_write_level1,
    external_walk_fetch_level1,
    1
);
cases!(
    external_walk_read_level2,
    external_walk_write_level2,
    external_walk_fetch_level2,
    2
);
cases!(
    external_walk_read_level3,
    external_walk_write_level3,
    external_walk_fetch_level3,
    3
);

fn backed_walk() -> Result<Machine, Fault> {
    let mut m = machine();
    for level in 0..3 {
        m.store((level + 1) * 4096, 8, ((level + 2) * 4096) | 3)?;
    }
    m.cpu.translation.ttbr[0] = 4096;
    m.cpu.translation.tcr = 16;
    m.cpu.translation.mair = 0xff;
    m.cpu.sctlr = 1;
    m.cpu.mode = Mode::User;
    Ok(m)
}

fn assert_fsc(result: Result<u64, Fault>, expected: u8) {
    let status = match result {
        Err(Fault::Translation { fsc, .. }) => Some(fsc),
        _ => None,
    };
    assert_eq!(status, Some(expected));
}

#[test]
fn controls_invalid_descriptors_keep_translation_fault_levels() -> Result<(), Fault> {
    for level in 0..=3 {
        let mut m = backed_walk()?;
        m.physical_write((level + 1) * 4096, 8, 0)?;
        assert_fsc(m.load(0, 8), 4 + level as u8);
        assert_fsc(m.store(0, 8, 0).map(|()| 0), 4 + level as u8);
    }
    Ok(())
}

#[test]
fn controls_missing_access_flag_keeps_access_flag_fault() -> Result<(), Fault> {
    let mut m = backed_walk()?;
    m.physical_write(4 * 4096, 8, 0x8043)?;
    assert_fsc(m.load(0, 8), 11);
    assert_fsc(m.store(0, 8, 0).map(|()| 0), 11);
    Ok(())
}

#[test]
fn controls_user_permission_denial_keeps_permission_fault() -> Result<(), Fault> {
    let mut m = backed_walk()?;
    m.physical_write(4 * 4096, 8, 0x8483)?;
    assert_fsc(m.load(0, 8), 15);
    assert_fsc(m.store(0, 8, 0).map(|()| 0), 15);
    Ok(())
}

mod darwin_16k {
    use super::*;

    fn three_level_walk(first_unreadable: u8) -> Result<Machine, Fault> {
        assert!((1..=3).contains(&first_unreadable));
        let mut m = machine();
        let outside_ram = m.ram.len() as u64;
        for level in 1..first_unreadable {
            let table = u64::from(level) * 16384;
            let next = if level + 1 == first_unreadable {
                outside_ram
            } else {
                table + 16384
            };
            m.store(table, 8, next | 3)?;
        }
        m.cpu.translation.ttbr[0] = if first_unreadable == 1 { outside_ram } else { 16384 };
        m.cpu.translation.tcr = 17 | (2 << 14);
        m.cpu.translation.mair = 0xff;
        m.cpu.sctlr = 1;
        m.cpu.mode = Mode::User;
        m.cpu.daif = 15;
        m.cpu.pc = 0;
        m.cpu.vbar = 0x10000;
        Ok(m)
    }

    fn check_data(level: u8, access: Access) -> Result<(), Fault> {
        let mut m = three_level_walk(level)?;
        let result = if access == Access::Read {
            m.load(0, 8)
        } else {
            m.store(0, 8, 0).map(|()| 0)
        };
        let classification = match result {
            Err(Fault::Translation { access, fsc, .. }) => Some((access, fsc)),
            _ => None,
        };
        assert_eq!(
            classification,
            Some((access, 0x14 + level)),
            "16KiB table-walk external abort at level {level}"
        );
        Ok(())
    }

    fn check_instruction(level: u8) -> Result<(), Fault> {
        let mut m = three_level_walk(level)?;
        m.instruction()?;
        assert_eq!(m.cpu.esr >> 26, 0x20);
        assert_eq!(
            m.cpu.esr & 63,
            u64::from(0x14 + level),
            "16KiB instruction table-walk external abort at level {level}"
        );
        assert!(m.cpu.mode == Mode::KernelHandler);
        assert_eq!(m.cpu.retired, 0);
        Ok(())
    }

    cases!(
        external_walk_16k_read_level1,
        external_walk_16k_write_level1,
        external_walk_16k_fetch_level1,
        1
    );
    cases!(
        external_walk_16k_read_level2,
        external_walk_16k_write_level2,
        external_walk_16k_fetch_level2,
        2
    );
    cases!(
        external_walk_16k_read_level3,
        external_walk_16k_write_level3,
        external_walk_16k_fetch_level3,
        3
    );
}
