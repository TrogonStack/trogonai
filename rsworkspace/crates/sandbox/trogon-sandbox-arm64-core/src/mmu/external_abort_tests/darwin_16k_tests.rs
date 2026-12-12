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
