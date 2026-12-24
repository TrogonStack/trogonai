use crate::{Fault, Machine};

fn execute(machine: &mut Machine, instruction: u32) -> Result<(), Fault> {
    machine.physical_write(machine.cpu.pc, 4, u64::from(instruction))?;
    machine.instruction()
}

#[test]
fn rev64_reverses_elements_inside_each_doubleword() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[1] = u128::from_le_bytes([
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ]);

    for (instruction, expected) in [
        (
            0x0e20_0820, // rev64.8b v0.8b, v1.8b
            u128::from_le_bytes([0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x4e20_0820, // rev64.16b v0.16b, v1.16b
            u128::from_le_bytes([
                0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00, 0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88,
            ]),
        ),
        (
            0x0e60_0820, // rev64.4h v0.4h, v1.4h
            u128::from_le_bytes([0x66, 0x77, 0x44, 0x55, 0x22, 0x33, 0x00, 0x11, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x4e60_0820, // rev64.8h v0.8h, v1.8h
            u128::from_le_bytes([
                0x66, 0x77, 0x44, 0x55, 0x22, 0x33, 0x00, 0x11, 0xee, 0xff, 0xcc, 0xdd, 0xaa, 0xbb, 0x88, 0x99,
            ]),
        ),
        (
            0x0ea0_0820, // rev64.2s v0.2s, v1.2s
            u128::from_le_bytes([0x44, 0x55, 0x66, 0x77, 0x00, 0x11, 0x22, 0x33, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x4ea0_0820, // rev64.4s v0.4s, v1.4s
            u128::from_le_bytes([
                0x44, 0x55, 0x66, 0x77, 0x00, 0x11, 0x22, 0x33, 0xcc, 0xdd, 0xee, 0xff, 0x88, 0x99, 0xaa, 0xbb,
            ]),
        ),
    ] {
        machine.cpu.vectors[0] = u128::MAX;
        execute(&mut machine, instruction)?;
        assert_eq!(machine.cpu.vectors[0], expected, "{instruction:#010x}");
    }
    Ok(())
}

#[test]
fn rev32_reverses_elements_inside_each_word() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[0] = u128::from_le_bytes([
        0xfd, 0xec, 0xf8, 0xa2, 0x11, 0x05, 0x49, 0xa6, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ]);

    for (instruction, expected) in [
        (
            0x2e20_0800, // rev32.8b v0.8b, v0.8b
            u128::from_le_bytes([0xa2, 0xf8, 0xec, 0xfd, 0xa6, 0x49, 0x05, 0x11, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x6e20_0800, // rev32.16b v0.16b, v0.16b
            u128::from_le_bytes([
                0xa2, 0xf8, 0xec, 0xfd, 0xa6, 0x49, 0x05, 0x11, 0xbb, 0xaa, 0x99, 0x88, 0xff, 0xee, 0xdd, 0xcc,
            ]),
        ),
        (
            0x2e60_0800, // rev32.4h v0.4h, v0.4h
            u128::from_le_bytes([0xf8, 0xa2, 0xfd, 0xec, 0x49, 0xa6, 0x11, 0x05, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x6e60_0800, // rev32.8h v0.8h, v0.8h
            u128::from_le_bytes([
                0xf8, 0xa2, 0xfd, 0xec, 0x49, 0xa6, 0x11, 0x05, 0xaa, 0xbb, 0x88, 0x99, 0xee, 0xff, 0xcc, 0xdd,
            ]),
        ),
    ] {
        machine.cpu.vectors[0] = u128::from_le_bytes([
            0xfd, 0xec, 0xf8, 0xa2, 0x11, 0x05, 0x49, 0xa6, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        ]);
        execute(&mut machine, instruction)?;
        assert_eq!(machine.cpu.vectors[0], expected, "{instruction:#010x}");
    }

    for instruction in [0x2ea0_0800, 0x6ea0_0800, 0x2ee0_0800] {
        assert!(matches!(
            execute(&mut machine, instruction),
            Err(Fault::Instruction { op, .. }) if op == instruction
        ));
    }
    Ok(())
}

#[test]
fn dot_product_accumulates_four_products_per_lane() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;

    machine.cpu.vectors[3] = u128::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 8, 0xff, 0x7f, 0x80, 2, 1, 2, 3, 4]);
    machine.cpu.vectors[2] = u128::from_le_bytes([10, 20, 30, 40, 1, 1, 1, 1, 2, 3, 4, 5, 1, 1, 1, 1]);

    for (instruction, initial, expected) in [
        (
            0x2e82_9461, // udot.2s v1, v3, v2
            u128::from_le_bytes([1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            u128::from_le_bytes([45, 1, 0, 0, 28, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x6e82_9461, // udot.4s v1, v3, v2
            u128::from_le_bytes([1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]),
            u128::from_le_bytes([45, 1, 0, 0, 28, 0, 0, 0, 136, 5, 0, 0, 14, 0, 0, 0]),
        ),
        (
            0x0e82_9461, // sdot.2s v1, v3, v2
            0,
            u128::from_le_bytes([44, 1, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        (
            0x4e82_9461, // sdot.4s v1, v3, v2
            0,
            u128::from_le_bytes([44, 1, 0, 0, 26, 0, 0, 0, 133, 0xff, 0xff, 0xff, 10, 0, 0, 0]),
        ),
    ] {
        machine.cpu.vectors[1] = initial;
        execute(&mut machine, instruction)?;
        assert_eq!(machine.cpu.vectors[1], expected, "{instruction:#010x}");
    }
    Ok(())
}

#[test]
fn uadalp_adds_unsigned_pairs_into_wider_lanes() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[4] = u128::from_le_bytes([1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
    machine.cpu.vectors[0] = u128::from_le_bytes([10, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0]);

    execute(&mut machine, 0x6ea0_6880)?; // uadalp.2d v0.2d, v4.4s
    assert_eq!(
        machine.cpu.vectors[0],
        u128::from_le_bytes([13, 0, 0, 0, 0, 0, 0, 0, 27, 0, 0, 0, 0, 0, 0, 0])
    );

    machine.cpu.vectors[0] = u128::MAX;
    execute(&mut machine, 0x2ea0_6880)?; // uadalp.2s v0.2s, v4.4h, clears the unused half
    assert_eq!(machine.cpu.vectors[0] >> 64, 0);
    Ok(())
}

#[test]
fn addp_sums_adjacent_lanes_and_clears_the_unused_half() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[0] = u128::from(2u64) | (u128::from(3u64) << 64);
    execute(&mut machine, 0x5ef1_b800)?; // addp d0, v0.2d
    assert_eq!(machine.cpu.vectors[0], 5);

    machine.cpu.vectors[0] = u128::from_le_bytes([1, 0, 0, 0, 2, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9]);
    machine.cpu.vectors[1] = u128::from_le_bytes([3, 0, 0, 0, 4, 0, 0, 0, 8, 8, 8, 8, 8, 8, 8, 8]);
    execute(&mut machine, 0x0ea1_bc00)?; // addp.2s v0.2s, v0.2s, v1.2s
    assert_eq!(
        machine.cpu.vectors[0],
        u128::from_le_bytes([3, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    );
    Ok(())
}

#[test]
fn mvn_inverts_each_byte_and_clears_the_unused_half() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[0] = u128::from_le_bytes([
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ]);

    execute(&mut machine, 0x2e20_5801)?; // mvn.8b v1.8b, v0.8b
    assert_eq!(
        machine.cpu.vectors[1],
        u128::from_le_bytes([0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0, 0, 0, 0, 0, 0, 0, 0])
    );

    execute(&mut machine, 0x6e20_5801)?; // mvn.16b v1.16b, v0.16b
    assert_eq!(
        machine.cpu.vectors[1],
        u128::from_le_bytes([
            0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
        ])
    );
    Ok(())
}

#[test]
fn fcvtzu_truncates_a_positive_single_toward_zero() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[1] = u128::from(0x4079_999a_u32); // 3.9f32
    execute(&mut machine, 0x1e39_002a)?; // fcvtzu w10, s1
    assert_eq!(machine.cpu.regs[10], 3);
    assert_eq!(machine.cpu.fpsr & (1 << 4), 1 << 4);
    machine.cpu.vectors[1] = u128::from((-2.5f32).to_bits());
    execute(&mut machine, 0x1e39_002a)?;
    assert_eq!(machine.cpu.regs[10], 0);
    assert_eq!(machine.cpu.fpsr & 1, 1);
    Ok(())
}

#[test]
fn fmsub_subtracts_the_product_from_the_addend() -> Result<(), Fault> {
    let mut image = [0; 64];
    image[56..60].copy_from_slice(b"ARM\x64");
    let mut machine = Machine::boot(&image, 1)?;
    machine.cpu.cpacr = 0x0030_0000;
    machine.cpu.vectors[0] = u128::from(3.0f32.to_bits());
    machine.cpu.vectors[1] = u128::from(2.0f32.to_bits());
    execute(&mut machine, 0x1f01_8000)?; // fmsub s0, s0, s1, s0
    assert_eq!(machine.cpu.vectors[0], u128::from((-3.0f32).to_bits()));
    Ok(())
}
