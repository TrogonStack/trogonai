use trogon_sandbox_arm64_core::{Fault, Machine};

fn execute(op: u32, left: [u8; 16], right: [u8; 16], dest: [u8; 16]) -> Result<[u8; 16], Fault> {
    let program = [
        0xd2a0_0604,
        0xd518_1044,
        0xd284_0003,
        0xf2a8_0003,
        0x3dc0_0060 | ((op >> 5) & 31),
        0x3dc0_2460 | ((op >> 16) & 31),
        0x3dc0_0460 | (op & 31),
        op,
        0x3d80_0460 | (op & 31),
        0xd53b_4424,
        0xf900_1864,
    ];
    let mut image = vec![0_u8; 64];
    image[..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    image[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    image[56..60].copy_from_slice(b"ARM\x64");
    for instruction in program {
        image.extend(instruction.to_le_bytes());
    }
    let mut machine = Machine::boot(&image, 1)?;
    for (base, bytes) in [(0_u64, left), (16, dest), (144, right)] {
        for (index, part) in bytes.as_chunks::<8>().0.iter().enumerate() {
            let mut word = [0_u8; 8];
            word.copy_from_slice(part);
            machine.store(0x4000_2000 + base + index as u64 * 8, 8, u64::from_le_bytes(word))?;
        }
    }
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let mut result = [0_u8; 16];
    for (index, part) in result.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        part.copy_from_slice(&machine.load(0x4000_2010 + index as u64 * 8, 8)?.to_le_bytes());
    }
    assert_eq!(machine.load(0x4000_2030, 8)?, 0);
    Ok(result)
}

#[test]
fn boot_vector_forms_match_hardware_lanes() -> Result<(), Fault> {
    let src = [
        0xfd, 0xec, 0xf8, 0xa2, 0x11, 0x05, 0x49, 0xa6, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ];
    let poisoned = [0xff; 16];
    assert_eq!(
        execute(0x2e20_0820, src, src, poisoned)?,
        [0xa2, 0xf8, 0xec, 0xfd, 0xa6, 0x49, 0x05, 0x11, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        execute(0x6e20_0820, src, src, poisoned)?,
        [
            0xa2, 0xf8, 0xec, 0xfd, 0xa6, 0x49, 0x05, 0x11, 0xbb, 0xaa, 0x99, 0x88, 0xff, 0xee, 0xdd, 0xcc,
        ]
    );
    assert_eq!(
        execute(0x2e60_0820, src, src, poisoned)?,
        [0xf8, 0xa2, 0xfd, 0xec, 0x49, 0xa6, 0x11, 0x05, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        execute(0x6e60_0820, src, src, poisoned)?,
        [
            0xf8, 0xa2, 0xfd, 0xec, 0x49, 0xa6, 0x11, 0x05, 0xaa, 0xbb, 0x88, 0x99, 0xee, 0xff, 0xcc, 0xdd,
        ]
    );
    assert_eq!(
        execute(0x2e20_5820, src, src, poisoned)?,
        [0x02, 0x13, 0x07, 0x5d, 0xee, 0xfa, 0xb6, 0x59, 0, 0, 0, 0, 0, 0, 0, 0,]
    );
    assert_eq!(execute(0x6e20_5820, src, src, poisoned)?, src.map(|byte| !byte));

    let pairs = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0];
    let acc = [10, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        execute(0x6ea0_6820, pairs, pairs, acc)?,
        [13, 0, 0, 0, 0, 0, 0, 0, 27, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        execute(0x4ea0_6820, pairs, pairs, acc)?,
        [13, 0, 0, 0, 0, 0, 0, 0, 27, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        execute(0x2ea0_6820, pairs, pairs, [0xff; 16])?,
        [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        execute(0x2e60_6820, pairs, pairs, [0xff; 16])?,
        [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        execute(0x6e60_6820, pairs, pairs, [0xff; 16])?,
        [0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]
    );
    assert_eq!(
        execute(0x0e60_6820, pairs, pairs, [0; 16])?,
        [1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    let signed = [0xff, 0x01, 0x80, 0x7f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        execute(0x0e20_6820, signed, signed, [0; 16])?,
        [0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );

    let left = [1, 0, 0, 0, 2, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9];
    let right = [3, 0, 0, 0, 4, 0, 0, 0, 8, 8, 8, 8, 8, 8, 8, 8];
    assert_eq!(
        execute(0x0ea2_bc20, left, right, poisoned)?,
        [3, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    let mut wide = [0_u8; 16];
    wide[..8].copy_from_slice(&2_u64.to_le_bytes());
    wide[8..].copy_from_slice(&3_u64.to_le_bytes());
    assert_eq!(
        execute(0x5ef1_b820, wide, wide, poisoned)?,
        [5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    Ok(())
}

#[test]
fn reserved_reverse_and_pairwise_sizes_fault() -> Result<(), Fault> {
    let input = [0x11; 16];
    for op in [0x2ea0_0820, 0x6ea0_0820, 0x2ee0_0820, 0x6ee0_6820, 0x0ee0_bc20] {
        assert!(matches!(
            execute(op, input, input, input),
            Err(Fault::Instruction { op: fault, .. }) if fault == op
        ));
    }
    Ok(())
}
