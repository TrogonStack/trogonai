use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, lhs: u64, rhs: u64, flags: u8) -> Result<(u64, u8), Fault> {
    let program = [
        0x5800_0200 | ((op >> 5) & 31),
        0x5800_0220 | ((op >> 16) & 31),
        0x5800_0243,
        0xd51b_4203,
        0x9100_03e7,
        op,
        0x1000_0205,
        0xf900_00a0 | (op & 31),
        0xd53b_4204,
        0xf900_04a4,
        0x9100_03e6,
        0xf900_08a6,
        0xf900_0ca7,
        0xd503_201f,
        0xd503_201f,
        0xd503_201f,
    ];
    let mut image = vec![0; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in program {
        image.extend(instruction.to_le_bytes());
    }
    image.extend(lhs.to_le_bytes());
    image.extend(rhs.to_le_bytes());
    image.extend((u64::from(flags) << 28).to_le_bytes());
    image.extend([0xff; 32]);
    let mut machine = Machine::boot(&image, 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let output = 0x4000_1098;
    assert_eq!(
        machine.load(output + 16, 8)?,
        machine.load(output + 24, 8)?,
        "register 31 must not write SP"
    );
    Ok((machine.load(output, 8)?, (machine.load(output + 8, 8)? >> 28) as u8))
}

#[test]
fn adcs_decodes_the_faulting_kernel_instruction() -> Result<(), Fault> {
    assert_eq!(execute(0xba0a_0108, u64::MAX, 0, 2)?, (0, 6));
    Ok(())
}

#[test]
fn ordinary_add_and_subtract_keep_their_existing_flag_behavior() -> Result<(), Fault> {
    for wide in [0, 1] {
        let width = 32 << wide;
        let mask = u64::MAX >> (64 - width);
        let sign = 1u64 << (width - 1);
        for (lhs, rhs) in [(0, mask), (mask, 1), (sign - 1, 1), (sign, mask)] {
            for (sub, set_flags) in [(false, false), (false, true), (true, false), (true, true)] {
                for flags in [13, 15] {
                    let op = 0x0b0a_0108 | (wide << 31) | (u32::from(sub) << 30) | (u32::from(set_flags) << 29);
                    let input = (flags & !2) | (u8::from(sub) << 1);
                    let (value, nzcv) = expected(lhs, rhs, input, sub, true, width);
                    assert_eq!(
                        execute(op, lhs, rhs, flags)?,
                        (value, if set_flags { nzcv } else { flags }),
                        "opcode {op:#010x}"
                    );
                }
            }
        }
    }
    Ok(())
}

fn signed(value: u64, width: u32) -> i128 {
    if value & (1u64 << (width - 1)) != 0 {
        i128::from(value) - (1i128 << width)
    } else {
        i128::from(value)
    }
}

fn expected(lhs: u64, rhs: u64, initial: u8, sub: bool, set_flags: bool, width: u32) -> (u64, u8) {
    let mask = u64::MAX >> (64 - width);
    let lhs = lhs & mask;
    let rhs = rhs & mask;
    let carry = initial & 2 != 0;
    let (value, carry_out, signed_value) = if sub {
        let borrow = u128::from(!carry);
        (
            lhs.wrapping_sub(rhs).wrapping_sub(u64::from(!carry)) & mask,
            u128::from(lhs) >= u128::from(rhs) + borrow,
            signed(lhs, width) - signed(rhs, width) - i128::from(!carry),
        )
    } else {
        let sum = u128::from(lhs) + u128::from(rhs) + u128::from(carry);
        (
            (sum as u64) & mask,
            sum > u128::from(mask),
            signed(lhs, width) + signed(rhs, width) + i128::from(carry),
        )
    };
    let flags = if set_flags {
        let sign = 1u64 << (width - 1);
        let limit = 1i128 << (width - 1);
        (u8::from(value & sign != 0) << 3)
            | (u8::from(value == 0) << 2)
            | (u8::from(carry_out) << 1)
            | u8::from(signed_value < -limit || signed_value >= limit)
    } else {
        initial
    };
    (value, flags)
}

#[test]
fn carry_arithmetic_observes_width_flags_borrow_and_zero_registers() -> Result<(), Fault> {
    for wide in [0, 1] {
        let width = 32 << wide;
        let mask = u64::MAX >> (64 - width);
        let sign = 1u64 << (width - 1);
        for (a, b) in [
            (0, 0),
            (0, mask),
            (mask, 0),
            (mask, 1),
            (sign - 1, 0),
            (sign - 1, 1),
            (sign, mask),
            (sign, 1),
            (sign, sign),
            (mask, mask),
        ] {
            let lhs = a | if wide == 0 { 0xa5a5_a5a5_0000_0000 } else { 0 };
            let rhs = b | if wide == 0 { 0x5a5a_5a5a_0000_0000 } else { 0 };
            for (sub, set_flags) in [(false, false), (false, true), (true, false), (true, true)] {
                for flags in [0, 2, 13, 15] {
                    for (rn, rm, rd) in [(8, 10, 8), (8, 10, 10), (31, 10, 8), (8, 31, 8), (8, 10, 31)] {
                        let op = 0x1a00_0000
                            | (wide << 31)
                            | (u32::from(sub) << 30)
                            | (u32::from(set_flags) << 29)
                            | (rm << 16)
                            | (rn << 5)
                            | rd;
                        let a = if rn == 31 { 0 } else { lhs };
                        let b = if rm == 31 { 0 } else { rhs };
                        let (value, nzcv) = expected(a, b, flags, sub, set_flags, width);
                        assert_eq!(
                            execute(op, lhs, rhs, flags)?,
                            (if rd == 31 { 0 } else { value }, nzcv),
                            "opcode {op:#010x}, lhs={a:#x}, rhs={b:#x}, NZCV={flags:#x}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}
