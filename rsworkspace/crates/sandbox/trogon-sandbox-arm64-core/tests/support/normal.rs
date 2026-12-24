use trogon_sandbox_arm64_core::{Fault, Machine};

pub fn enable_normal_memory(machine: &mut Machine, user: bool) -> Result<(), Fault> {
    const TABLE: u64 = 0x4008_0000;
    const BOOT: u64 = 0x4007_0000;
    machine.store(TABLE, 8, 0x401)?;
    if user {
        machine.store(TABLE + 8, 8, TABLE + 4096 + 3)?;
        machine.store(TABLE + 4096, 8, TABLE + 8192 + 3)?;
        for page in 0..256_u64 {
            let flags = if matches!(page, 0 | 1 | 0x70) { 0x4c7 } else { 0x447 };
            machine.store(TABLE + 8192 + page * 8, 8, 0x4000_0000 + page * 4096 + flags)?;
        }
    } else {
        machine.store(TABLE + 8, 8, 0x4000_0405)?;
    }
    let mut code = Vec::new();
    for (value, register) in [
        (TABLE, 0xd518_2014),
        (25, 0xd518_2054),
        (0xff00, 0xd518_a214),
        (0x800001, 0xd518_1014),
    ] {
        for half in 0..4 {
            code.push(
                (if half == 0 { 0xd280_0014 } else { 0xf280_0014 })
                    | (half << 21)
                    | (((value >> (16 * half)) as u32 & 0xffff) << 5),
            );
        }
        code.push(register);
    }
    let branch_pc = BOOT + code.len() as u64 * 4;
    code.push(0x1400_0000 | (((0x4000_1000_i64 - branch_pc as i64) >> 2) as u32 & 0x03ff_ffff));
    for (index, instruction) in code.iter().enumerate() {
        machine.store(BOOT + index as u64 * 4, 4, u64::from(*instruction))?;
    }
    let original = machine.load(0x4000_1000, 4)?;
    machine.store(0x4000_1000, 4, 0x1400_0000 | ((BOOT - 0x4000_1000) >> 2))?;
    machine.instruction()?;
    machine.store(0x4000_1000, 4, original)?;
    for _ in code {
        machine.instruction()?;
    }
    Ok(())
}
