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
