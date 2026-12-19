use trogon_sandbox_arm64_core::{Fault, Machine};

const AESE: u32 = 0x4e28_4800;
const AESD: u32 = 0x4e28_5800;
const AESMC: u32 = 0x4e28_6800;
const AESIMC: u32 = 0x4e28_7800;
const PROBE_AESE: u32 = 0x4e28_4821;
const INPUT: u64 = 0x4003_0000;
const CAPTURE: u64 = 0x4005_0000;

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76, 0xca, 0x82, 0xc9,
    0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0, 0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f,
    0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07,
    0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75, 0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3,
    0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58,
    0xcf, 0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8, 0x51, 0xa3,
    0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2, 0xcd, 0x0c, 0x13, 0xec, 0x5f,
    0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88,
    0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb, 0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac,
    0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a,
    0xae, 0x08, 0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a, 0x70,
    0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e, 0xe1, 0xf8, 0x98, 0x11,
    0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf, 0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42,
    0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

fn image(code: &[u32]) -> Vec<u8> {
    let mut data = vec![0_u8; 64];
    data[0..4].copy_from_slice(&0x1400_0010_u32.to_le_bytes());
    data[8..16].copy_from_slice(&0x1000_u64.to_le_bytes());
    data[16..24].copy_from_slice(&4096_u64.to_le_bytes());
    data[56..60].copy_from_slice(b"ARM\x64");
    for op in code {
        data.extend(op.to_le_bytes());
    }
    data
}

fn constant(code: &mut Vec<u32>, register: u32, value: u64) {
    for half in 0..4 {
        code.push(
            (if half == 0 { 0xd280_0000 } else { 0xf280_0000 })
                | (half << 21)
                | (((value >> (16 * half)) as u32 & 0xffff) << 5)
                | register,
        );
    }
}

fn enable_simd(code: &mut Vec<u32>) {
    code.extend([0xd2a0_0600 | 21, 0xd518_1040 | 21]);
}

fn ldr_q(rt: u32, rn: u32, offset: u32) -> u32 {
    assert_eq!(offset % 16, 0);
    0x3dc0_0000 | ((offset / 16) << 10) | (rn << 5) | rt
}

fn str_q(rt: u32, rn: u32, offset: u32) -> u32 {
    assert_eq!(offset % 16, 0);
    0x3d80_0000 | ((offset / 16) << 10) | (rn << 5) | rt
}

fn aes2(base: u32, rd: u32, rn: u32) -> u32 {
    base | (rn << 5) | rd
}

fn inv_sbox() -> [u8; 256] {
    let mut table = [0_u8; 256];
    for (index, value) in SBOX.iter().copied().enumerate() {
        table[usize::from(value)] = index as u8;
    }
    table
}

fn xtime(value: u8) -> u8 {
    let reduced = if value & 0x80 != 0 { 0x1b } else { 0 };
    (value << 1) ^ reduced
}

fn gmul(mut left: u8, mut right: u8) -> u8 {
    let mut product = 0_u8;
    for _ in 0..8 {
        if right & 1 != 0 {
            product ^= left;
        }
        left = xtime(left);
        right >>= 1;
    }
    product
}

fn shift_rows(bytes: [u8; 16], inverse: bool) -> [u8; 16] {
    let mut result = [0_u8; 16];
    for column in 0..4 {
        for row in 0..4 {
            let source = if inverse {
                (column + 4 - row) % 4
            } else {
                (column + row) % 4
            };
            result[column * 4 + row] = bytes[source * 4 + row];
        }
    }
    result
}

fn sub_bytes(bytes: [u8; 16], inverse: bool) -> [u8; 16] {
    let table = if inverse { inv_sbox() } else { SBOX };
    bytes.map(|value| table[usize::from(value)])
}

fn mix_columns(bytes: [u8; 16], inverse: bool) -> [u8; 16] {
    let mut result = [0_u8; 16];
    for column in 0..4 {
        let offset = column * 4;
        let s = [bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]];
        let mixed = if inverse {
            [
                gmul(s[0], 0x0e) ^ gmul(s[1], 0x0b) ^ gmul(s[2], 0x0d) ^ gmul(s[3], 0x09),
                gmul(s[0], 0x09) ^ gmul(s[1], 0x0e) ^ gmul(s[2], 0x0b) ^ gmul(s[3], 0x0d),
                gmul(s[0], 0x0d) ^ gmul(s[1], 0x09) ^ gmul(s[2], 0x0e) ^ gmul(s[3], 0x0b),
                gmul(s[0], 0x0b) ^ gmul(s[1], 0x0d) ^ gmul(s[2], 0x09) ^ gmul(s[3], 0x0e),
            ]
        } else {
            let t = s[0] ^ s[1] ^ s[2] ^ s[3];
            [
                s[0] ^ t ^ xtime(s[0] ^ s[1]),
                s[1] ^ t ^ xtime(s[1] ^ s[2]),
                s[2] ^ t ^ xtime(s[2] ^ s[3]),
                s[3] ^ t ^ xtime(s[3] ^ s[0]),
            ]
        };
        result[offset..offset + 4].copy_from_slice(&mixed);
    }
    result
}

fn aese(state: u128, key: u128) -> u128 {
    let mut bytes = (state ^ key).to_le_bytes();
    bytes = sub_bytes(shift_rows(bytes, false), false);
    u128::from_le_bytes(bytes)
}

fn aesd(state: u128, key: u128) -> u128 {
    let mut bytes = (state ^ key).to_le_bytes();
    bytes = sub_bytes(shift_rows(bytes, true), true);
    u128::from_le_bytes(bytes)
}

fn aesmc(source: u128) -> u128 {
    u128::from_le_bytes(mix_columns(source.to_le_bytes(), false))
}

fn aesimc(source: u128) -> u128 {
    u128::from_le_bytes(mix_columns(source.to_le_bytes(), true))
}

fn next_random(state: &mut u32) -> u32 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 17;
    value ^= value << 5;
    *state = value;
    value
}

fn random_vector(state: &mut u32) -> u128 {
    u128::from(next_random(state))
        | (u128::from(next_random(state)) << 32)
        | (u128::from(next_random(state)) << 64)
        | (u128::from(next_random(state)) << 96)
}

fn input_values(registers: &[(u32, u128)]) -> Vec<(u32, u128)> {
    let mut result: Vec<(u32, u128)> = Vec::new();
    for (register, value) in registers {
        if let Some((_, existing)) = result.iter_mut().find(|(existing, _)| existing == register) {
            assert_eq!(existing, value);
        } else {
            result.push((*register, *value));
        }
    }
    result
}

fn run_vectors(op: u32, inputs: &[(u32, u128)], destination: u32) -> Result<u128, Fault> {
    let inputs = input_values(inputs);
    let mut code = Vec::new();
    enable_simd(&mut code);
    constant(&mut code, 20, INPUT);
    for (slot, (register, _)) in inputs.iter().enumerate() {
        code.push(ldr_q(*register, 20, (slot * 16) as u32));
    }
    code.push(op);
    constant(&mut code, 20, CAPTURE);
    code.push(str_q(destination, 20, 0));
    let mut machine = Machine::boot(&image(&code), 1)?;
    for (slot, (_, value)) in inputs.iter().enumerate() {
        let bytes = value.to_le_bytes();
        for (half, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
            machine.store(INPUT + (slot * 16 + half * 8) as u64, 8, u64::from_le_bytes(*chunk))?;
        }
    }
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    let low = machine.load(CAPTURE, 8)?;
    let high = machine.load(CAPTURE + 8, 8)?;
    Ok(u128::from(low) | (u128::from(high) << 64))
}

fn alias_cases(state: u128, key: u128) -> Vec<(u32, u32, u128, u128)> {
    vec![
        (0, 1, state, key),
        (5, 5, state, state),
        (31, 30, state, key),
        (31, 31, state, state),
    ]
}

fn store_bytes(machine: &mut Machine, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
    for (index, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
        machine.store(addr + (index * 8) as u64, 8, u64::from_le_bytes(*chunk))?;
    }
    Ok(())
}

fn load_bytes(machine: &mut Machine, addr: u64) -> Result<[u8; 16], Fault> {
    let mut bytes = [0_u8; 16];
    for (index, chunk) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        chunk.copy_from_slice(&machine.load(addr + (index * 8) as u64, 8)?.to_le_bytes());
    }
    Ok(bytes)
}

fn expand_aes128(key: [u8; 16]) -> [[u8; 16]; 11] {
    const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];
    let mut words = [0_u8; 176];
    words[..16].copy_from_slice(&key);
    let mut generated = 16;
    let mut rcon = 0;
    while generated < 176 {
        let mut temp = [
            words[generated - 4],
            words[generated - 3],
            words[generated - 2],
            words[generated - 1],
        ];
        if generated % 16 == 0 {
            temp.rotate_left(1);
            temp = temp.map(|value| SBOX[usize::from(value)]);
            temp[0] ^= RCON[rcon];
            rcon += 1;
        }
        for byte in temp {
            words[generated] = words[generated - 16] ^ byte;
            generated += 1;
        }
    }
    std::array::from_fn(|round| {
        let start = round * 16;
        let mut round_key = [0_u8; 16];
        round_key.copy_from_slice(&words[start..start + 16]);
        round_key
    })
}

fn inverse_round_keys(keys: [[u8; 16]; 11]) -> [[u8; 16]; 11] {
    let mut inverse = keys;
    inverse.reverse();
    for key in inverse.iter_mut().skip(1).take(9) {
        *key = mix_columns(*key, true);
    }
    inverse
}

#[test]
fn probe_aese_opcode_writes_the_aes_sbox_of_zero() -> Result<(), Fault> {
    let zeros = 0_u128;
    assert_eq!(
        run_vectors(PROBE_AESE, &[(1, zeros)], 1)?,
        u128::from_le_bytes([0x63; 16]),
        "guest AESE opcode {PROBE_AESE:#010x}"
    );
    Ok(())
}

#[test]
fn probe_aesmc_preserves_the_sbox_of_zero() -> Result<(), Fault> {
    assert_eq!(
        run_vectors(aes2(AESMC, 1, 1), &[(1, u128::from_le_bytes([0x63; 16]))], 1)?,
        u128::from_le_bytes([0x63; 16])
    );
    Ok(())
}

#[test]
fn aese_matches_the_arm_reference_including_overlap() -> Result<(), Fault> {
    let mut random = 0x1234_5678;
    for _ in 0..8 {
        let state = random_vector(&mut random);
        let key = random_vector(&mut random);
        for (d, n, left, right) in alias_cases(state, key) {
            let registers = input_values(&[(d, left), (n, right)]);
            assert_eq!(
                run_vectors(aes2(AESE, d, n), &registers, d)?,
                aese(left, right),
                "AESE d {d} n {n}"
            );
        }
    }
    Ok(())
}

#[test]
fn aesd_matches_the_arm_reference_including_overlap() -> Result<(), Fault> {
    let mut random = 0x9e37_79b9;
    for _ in 0..8 {
        let state = random_vector(&mut random);
        let key = random_vector(&mut random);
        for (d, n, left, right) in alias_cases(state, key) {
            let registers = input_values(&[(d, left), (n, right)]);
            assert_eq!(
                run_vectors(aes2(AESD, d, n), &registers, d)?,
                aesd(left, right),
                "AESD d {d} n {n}"
            );
        }
    }
    Ok(())
}

#[test]
fn aesmc_and_aesimc_match_the_arm_reference_including_overlap() -> Result<(), Fault> {
    let mut random = 7;
    for _ in 0..8 {
        let source = random_vector(&mut random);
        for (d, n) in [(0, 1), (5, 5), (31, 30), (31, 31)] {
            let registers = if d == n {
                input_values(&[(d, source)])
            } else {
                input_values(&[(d, 0), (n, source)])
            };
            assert_eq!(
                run_vectors(aes2(AESMC, d, n), &registers, d)?,
                aesmc(source),
                "AESMC d {d} n {n}"
            );
            assert_eq!(
                run_vectors(aes2(AESIMC, d, n), &registers, d)?,
                aesimc(source),
                "AESIMC d {d} n {n}"
            );
        }
    }
    Ok(())
}

#[test]
fn aes128_encrypt_and_decrypt_match_fips_197() -> Result<(), Fault> {
    let plaintext = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ];
    let key = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    ];
    let expected = [
        0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a,
    ];
    let keys = expand_aes128(key);
    let inverse = inverse_round_keys(keys);
    let mut code = Vec::new();
    enable_simd(&mut code);
    constant(&mut code, 20, INPUT);
    code.push(ldr_q(0, 20, 0));
    for round in 0..10 {
        code.push(ldr_q(1, 20, (16 + round * 16) as u32));
        code.push(aes2(AESE, 0, 1));
        if round != 9 {
            code.push(aes2(AESMC, 0, 0));
        }
    }
    code.push(ldr_q(1, 20, 16 + 10 * 16));
    code.push(0x6e20_1c00 | (1 << 16));
    constant(&mut code, 20, CAPTURE);
    code.push(str_q(0, 20, 0));
    constant(&mut code, 21, INPUT_INV);
    for round in 0..10 {
        code.push(ldr_q(1, 21, (round * 16) as u32));
        code.push(aes2(AESD, 0, 1));
        if round != 9 {
            code.push(aes2(AESIMC, 0, 0));
        }
    }
    code.push(ldr_q(1, 21, 10 * 16));
    code.push(0x6e20_1c00 | (1 << 16));
    constant(&mut code, 20, CAPTURE);
    code.push(str_q(0, 20, 16));

    let mut machine = Machine::boot(&image(&code), 1)?;
    store_bytes(&mut machine, INPUT, &plaintext)?;
    for (round, round_key) in keys.iter().enumerate() {
        store_bytes(&mut machine, INPUT + 16 + (round as u64) * 16, round_key)?;
    }
    for (round, round_key) in inverse.iter().enumerate() {
        store_bytes(&mut machine, INPUT_INV + (round as u64) * 16, round_key)?;
    }
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    assert_eq!(load_bytes(&mut machine, CAPTURE)?, expected);
    assert_eq!(load_bytes(&mut machine, CAPTURE + 16)?, plaintext);
    Ok(())
}

const INPUT_INV: u64 = 0x4004_0000;

#[test]
fn unallocated_and_pmull_aes_neighbors_remain_undefined() -> Result<(), Fault> {
    let mut encodings = vec![
        AESE ^ (1 << 30),
        aes2(AESE, 0, 1) | (1 << 22),
        aes2(AESE, 0, 1) | (2 << 22),
        aes2(AESE, 0, 1) | (3 << 22),
        aes2(AESE, 0, 1) ^ (1 << 19),
        aes2(AESE, 0, 1) ^ (1 << 21),
        aes2(AESE, 0, 1) ^ (1 << 10),
        0x4e28_0800,
        0x4e28_1800,
        0x4e28_2800,
        0x4e28_3800,
        0x4e28_8800,
    ];
    encodings.extend((0..4).map(|opcode| (aes2(AESE, 0, 1) & !(0xf << 12)) | (opcode << 12)));
    for op in encodings {
        let registers = input_values(&[(0, 1), (1, 2)]);
        assert!(
            matches!(run_vectors(op, &registers, 0), Err(Fault::Instruction { op: fault, .. }) if fault == op),
            "opcode {op:#010x} must remain undefined"
        );
    }
    Ok(())
}

#[test]
fn aes_instructions_require_simd_access() -> Result<(), Fault> {
    for op in [PROBE_AESE, aes2(AESD, 0, 1), aes2(AESMC, 0, 1), aes2(AESIMC, 0, 1)] {
        let code = [0xd518_1040 | 21, op];
        let mut machine = Machine::boot(&image(&code), 1)?;
        for _ in 0..2 {
            machine.instruction()?;
        }
        machine.instruction()?;
        let snapshot = machine.snapshot();
        let esr = u64::from_le_bytes(snapshot[112..120].try_into().map_err(|_| Fault::Snapshot)?);
        assert_eq!(esr, (7 << 26) | (1 << 25), "opcode {op:#010x}");
    }
    Ok(())
}

#[test]
fn isar0_advertises_aes_with_pmull() -> Result<(), Fault> {
    let program = [0x9280_000c, 0xd538_060c, 0xd283_0001, 0xf2a8_0001, 0xf900_002c];
    let mut machine = Machine::boot(&image(&program), 1)?;
    for _ in 0..=program.len() {
        machine.instruction()?;
    }
    let value = machine.load(0x4000_1800, 8)?;
    assert_eq!(value, (2 << 20) | (1 << 12) | (1 << 8) | (2 << 4));
    assert_eq!((value >> 4) & 0xf, 2);
    Ok(())
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
#[path = "aes/host_oracle_tests.rs"]
mod host_oracle_tests;
