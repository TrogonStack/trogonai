use sha2::{Digest as _, Sha256};

use trogon_sandbox_arm64_core::{Fault, Machine};

const SHA1C: u32 = 0x5e00_0000;
const SHA1P: u32 = 0x5e00_1000;
const SHA1M: u32 = 0x5e00_2000;
const SHA1SU0: u32 = 0x5e00_3000;
const SHA256H: u32 = 0x5e00_4000;
const SHA256H2: u32 = 0x5e00_5000;
const SHA256SU1: u32 = 0x5e00_6000;
const SHA1H: u32 = 0x5e28_0800;
const SHA1SU1: u32 = 0x5e28_1800;
const SHA256SU0: u32 = 0x5e28_2800;

const INPUT: u64 = 0x4003_0000;
const CAPTURE: u64 = 0x4005_0000;
const STATE: u64 = 0x4002_0000;
const SCHEDULE: u64 = 0x4003_0000;
const KTABLE: u64 = 0x4004_0000;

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

fn mov_v(rd: u32, rn: u32) -> u32 {
    0x4ea0_1c00 | (rn << 16) | (rn << 5) | rd
}

fn add_v(rd: u32, rn: u32, rm: u32) -> u32 {
    0x4ea0_8400 | (rm << 16) | (rn << 5) | rd
}

fn add_x(rd: u32, rn: u32, immediate: u32) -> u32 {
    0x9100_0000 | (immediate << 10) | (rn << 5) | rd
}

fn sha3(base: u32, rd: u32, rn: u32, rm: u32) -> u32 {
    base | (rm << 16) | (rn << 5) | rd
}

fn sha2reg(base: u32, rd: u32, rn: u32) -> u32 {
    base | (rn << 5) | rd
}

fn lanes(value: u128) -> [u32; 4] {
    std::array::from_fn(|lane| (value >> (lane * 32)) as u32)
}

fn vector(lanes: [u32; 4]) -> u128 {
    lanes
        .into_iter()
        .enumerate()
        .fold(0_u128, |value, (lane, word)| value | (u128::from(word) << (lane * 32)))
}

fn rol(value: u32, amount: u32) -> u32 {
    value.rotate_left(amount)
}

fn choose(x: u32, y: u32, z: u32) -> u32 {
    ((y ^ z) & x) ^ z
}

fn majority(x: u32, y: u32, z: u32) -> u32 {
    (x & y) | ((x | y) & z)
}

fn parity(x: u32, y: u32, z: u32) -> u32 {
    x ^ y ^ z
}

fn sigma0(value: u32) -> u32 {
    value.rotate_right(2) ^ value.rotate_right(13) ^ value.rotate_right(22)
}

fn sigma1(value: u32) -> u32 {
    value.rotate_right(6) ^ value.rotate_right(11) ^ value.rotate_right(25)
}

fn small_sigma0(value: u32) -> u32 {
    value.rotate_right(7) ^ value.rotate_right(18) ^ (value >> 3)
}

fn small_sigma1(value: u32) -> u32 {
    value.rotate_right(17) ^ value.rotate_right(19) ^ (value >> 10)
}

fn sha256_hash(x: u128, y: u128, w: u128, part1: bool) -> u128 {
    let mut x = lanes(x);
    let mut y = lanes(y);
    let w = lanes(w);
    for word in w {
        let chs = choose(y[0], y[1], y[2]);
        let maj = majority(x[0], x[1], x[2]);
        let t = y[3].wrapping_add(sigma1(y[0])).wrapping_add(chs).wrapping_add(word);
        x[3] = t.wrapping_add(x[3]);
        y[3] = t.wrapping_add(sigma0(x[0])).wrapping_add(maj);
        let next_x = [y[3], x[0], x[1], x[2]];
        let next_y = [x[3], y[0], y[1], y[2]];
        x = next_x;
        y = next_y;
    }
    vector(if part1 { x } else { y })
}

fn sha256_su0(x: u128, y: u128) -> u128 {
    let x = lanes(x);
    let y = lanes(y);
    let t = [x[1], x[2], x[3], y[0]];
    vector(std::array::from_fn(|lane| small_sigma0(t[lane]).wrapping_add(x[lane])))
}

fn sha256_su1(x: u128, y: u128, z: u128) -> u128 {
    let x = lanes(x);
    let y = lanes(y);
    let z = lanes(z);
    let t0 = [y[1], y[2], y[3], z[0]];
    let mut result = [0_u32; 4];
    result[0] = small_sigma1(z[2]).wrapping_add(x[0]).wrapping_add(t0[0]);
    result[1] = small_sigma1(z[3]).wrapping_add(x[1]).wrapping_add(t0[1]);
    result[2] = small_sigma1(result[0]).wrapping_add(x[2]).wrapping_add(t0[2]);
    result[3] = small_sigma1(result[1]).wrapping_add(x[3]).wrapping_add(t0[3]);
    vector(result)
}

fn sha1_hash(x: u128, e: u32, w: u128, function: fn(u32, u32, u32) -> u32) -> u128 {
    let mut x = lanes(x);
    let mut y = e;
    let w = lanes(w);
    for word in w {
        let t = function(x[1], x[2], x[3]);
        y = y.wrapping_add(rol(x[0], 5)).wrapping_add(t).wrapping_add(word);
        x[1] = rol(x[1], 30);
        let next_x = [y, x[0], x[1], x[2]];
        let next_y = x[3];
        x = next_x;
        y = next_y;
    }
    vector(x)
}

fn sha1_su0(x: u128, y: u128, z: u128) -> u128 {
    let x = lanes(x);
    let y = lanes(y);
    let z = lanes(z);
    let t = [x[2], x[3], y[0], y[1]];
    vector(std::array::from_fn(|lane| t[lane] ^ x[lane] ^ z[lane]))
}

fn sha1_su1(x: u128, y: u128) -> u128 {
    let x = lanes(x);
    let y = lanes(y);
    let t = [x[0] ^ y[1], x[1] ^ y[2], x[2] ^ y[3], x[3]];
    vector([rol(t[0], 1), rol(t[1], 1), rol(t[2], 1), rol(t[3], 1) ^ rol(t[0], 2)])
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
    vector(std::array::from_fn(|_| next_random(state)))
}

fn alias_cases(x: u128, y: u128, w: u128) -> Vec<(u32, u32, u32, u128, u128, u128)> {
    vec![
        (0, 1, 2, x, y, w),
        (5, 5, 6, x, x, w),
        (5, 6, 5, x, y, x),
        (5, 6, 6, x, y, y),
        (31, 30, 31, x, y, x),
        (31, 31, 31, x, x, x),
    ]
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

struct Execution {
    vectors: Vec<u128>,
    retired: u64,
}

fn execute(
    code: &[u32],
    setup: impl FnOnce(&mut Machine) -> Result<(), Fault>,
    output_count: usize,
) -> Result<Execution, Fault> {
    let mut machine = Machine::boot(&image(code), 1)?;
    setup(&mut machine)?;
    for _ in 0..=code.len() {
        machine.instruction()?;
    }
    let snapshot = machine.snapshot();
    let retired = u64::from_le_bytes(snapshot[40..48].try_into().map_err(|_| Fault::Snapshot)?);
    let mut vectors = Vec::new();
    for slot in 0..output_count {
        let low = machine.load(CAPTURE + (slot * 16) as u64, 8)?;
        let high = machine.load(CAPTURE + (slot * 16 + 8) as u64, 8)?;
        vectors.push(u128::from(low) | (u128::from(high) << 64));
    }
    Ok(Execution { vectors, retired })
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
    let execution = execute(
        &code,
        |machine| {
            for (slot, (_, value)) in inputs.iter().enumerate() {
                let bytes = value.to_le_bytes();
                for (half, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
                    machine.store(INPUT + (slot * 16 + half * 8) as u64, 8, u64::from_le_bytes(*chunk))?;
                }
            }
            Ok(())
        },
        1,
    )?;
    Ok(execution.vectors[0])
}

fn assert_sha3(
    base: u32,
    inputs: (u128, u128, u128),
    expected: impl Fn(u128, u128, u128) -> u128,
) -> Result<(), Fault> {
    for (d, n, m, x, y, w) in alias_cases(inputs.0, inputs.1, inputs.2) {
        let registers = input_values(&[(d, x), (n, y), (m, w)]);
        assert_eq!(
            run_vectors(sha3(base, d, n, m), &registers, d)?,
            expected(x, y, w),
            "base {base:#010x}, d {d}, n {n}, m {m}"
        );
    }
    Ok(())
}

#[test]
fn sha256h_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 1;
    assert_sha3(
        SHA256H,
        (
            random_vector(&mut random),
            random_vector(&mut random),
            random_vector(&mut random),
        ),
        |x, y, w| sha256_hash(x, y, w, true),
    )
}

#[test]
fn sha256h2_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 2;
    assert_sha3(
        SHA256H2,
        (
            random_vector(&mut random),
            random_vector(&mut random),
            random_vector(&mut random),
        ),
        |x, y, w| sha256_hash(y, x, w, false),
    )
}

#[test]
fn sha256su0_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 3;
    let x = random_vector(&mut random);
    let y = random_vector(&mut random);
    for (d, n) in [(0, 1), (2, 2), (31, 30), (31, 31)] {
        let x = if d == n { y } else { x };
        let registers = input_values(&[(d, x), (n, y)]);
        assert_eq!(run_vectors(sha2reg(SHA256SU0, d, n), &registers, d)?, sha256_su0(x, y));
    }
    Ok(())
}

#[test]
fn sha256su1_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 4;
    assert_sha3(
        SHA256SU1,
        (
            random_vector(&mut random),
            random_vector(&mut random),
            random_vector(&mut random),
        ),
        sha256_su1,
    )
}

#[test]
fn sha1c_sha1p_sha1m_match_arm_reference() -> Result<(), Fault> {
    let mut random = 5;
    let x = random_vector(&mut random);
    let e = next_random(&mut random);
    let w = random_vector(&mut random);
    for (base, function) in [
        (SHA1C, choose as fn(u32, u32, u32) -> u32),
        (SHA1P, parity),
        (SHA1M, majority),
    ] {
        for (d, n, m, xv, e, wv) in [
            (0, 1, 2, x, e, w),
            (5, 5, 6, x, x as u32, w),
            (5, 6, 5, x, e, x),
            (5, 6, 6, x, e, u128::from(e)),
            (31, 31, 31, x, x as u32, x),
        ] {
            let nv = if n == d {
                xv
            } else if n == m {
                wv
            } else {
                u128::from(e)
            };
            let mv = if m == d {
                xv
            } else if m == n {
                nv
            } else {
                wv
            };
            let registers = input_values(&[(d, xv), (n, nv), (m, mv)]);
            assert_eq!(
                run_vectors(sha3(base, d, n, m), &registers, d)?,
                sha1_hash(xv, e, wv, function),
                "base {base:#010x}, d {d}, n {n}, m {m}"
            );
        }
    }
    Ok(())
}

#[test]
fn sha1h_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 6;
    let e = next_random(&mut random);
    for (d, n) in [(0, 1), (2, 2), (31, 30), (31, 31)] {
        let registers = input_values(&[(d, u128::from(e)), (n, u128::from(e))]);
        assert_eq!(
            run_vectors(sha2reg(SHA1H, d, n), &registers, d)?,
            u128::from(rol(e, 30))
        );
    }
    Ok(())
}

#[test]
fn sha1su0_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 7;
    assert_sha3(
        SHA1SU0,
        (
            random_vector(&mut random),
            random_vector(&mut random),
            random_vector(&mut random),
        ),
        sha1_su0,
    )
}

#[test]
fn sha1su1_matches_arm_reference() -> Result<(), Fault> {
    let mut random = 8;
    let x = random_vector(&mut random);
    let y = random_vector(&mut random);
    for (d, n) in [(0, 1), (2, 2), (31, 30), (31, 31)] {
        let x = if d == n { y } else { x };
        let registers = input_values(&[(d, x), (n, y)]);
        assert_eq!(run_vectors(sha2reg(SHA1SU1, d, n), &registers, d)?, sha1_su1(x, y));
    }
    Ok(())
}

#[test]
fn unallocated_sha_encodings_remain_undefined() -> Result<(), Fault> {
    let mut encodings = Vec::new();
    for size in 1..4 {
        encodings.push(sha3(SHA256H | (size << 22), 0, 1, 2));
        encodings.push(sha2reg(SHA256SU0 | (size << 22), 0, 1));
    }
    encodings.push(sha3(SHA1C | (7 << 10), 0, 1, 2));
    for opcode in 3..16 {
        encodings.push(sha2reg(SHA1H | (opcode << 12), 0, 1));
    }
    for op in encodings {
        let registers = input_values(&[(0, 1), (1, 2), (2, 3)]);
        assert!(
            matches!(run_vectors(op, &registers, 0), Err(Fault::Instruction { op: fault, .. }) if fault == op),
            "opcode {op:#010x} must remain undefined"
        );
    }
    Ok(())
}

#[test]
fn sha_instructions_require_simd_access() -> Result<(), Fault> {
    let code = [0xd518_1040 | 21, sha3(SHA256H, 0, 1, 2)];
    let mut machine = Machine::boot(&image(&code), 1)?;
    for _ in 0..2 {
        machine.instruction()?;
    }
    machine.instruction()?;
    let snapshot = machine.snapshot();
    let esr = u64::from_le_bytes(snapshot[112..120].try_into().map_err(|_| Fault::Snapshot)?);
    assert_eq!(esr, (7 << 26) | (1 << 25));
    Ok(())
}

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn padded_blocks(data: &[u8]) -> Vec<[u32; 16]> {
    let mut bytes = data.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    bytes.push(0x80);
    while bytes.len() % 64 != 56 {
        bytes.push(0);
    }
    bytes.extend(bit_len.to_be_bytes());
    bytes
        .as_chunks::<64>()
        .0
        .iter()
        .map(|block| {
            std::array::from_fn(|word| u32::from_be_bytes(block[word * 4..word * 4 + 4].try_into().unwrap_or_default()))
        })
        .collect()
}

fn sha256_program(blocks: usize) -> Vec<u32> {
    let mut code = Vec::new();
    enable_simd(&mut code);
    constant(&mut code, 20, STATE);
    code.extend([ldr_q(16, 20, 0), ldr_q(17, 20, 16)]);
    constant(&mut code, 20, SCHEDULE);
    constant(&mut code, 21, KTABLE);
    constant(&mut code, 22, CAPTURE);
    for _ in 0..blocks {
        code.extend([mov_v(18, 16), mov_v(19, 17)]);
        for register in 0..4 {
            code.push(ldr_q(register, 20, register * 16));
        }
        for group in 0..16_u32 {
            let w = group % 4;
            let w1 = (group + 1) % 4;
            let w2 = (group + 2) % 4;
            let w3 = (group + 3) % 4;
            code.push(mov_v(20, 16));
            code.push(ldr_q(5, 21, group * 16));
            code.push(add_v(4, w, 5));
            code.push(sha3(SHA256H, 16, 17, 4));
            code.push(sha3(SHA256H2, 17, 20, 4));
            if group < 12 {
                code.push(sha2reg(SHA256SU0, w, w1));
                code.push(sha3(SHA256SU1, w, w2, w3));
            }
        }
        code.extend([add_v(16, 16, 18), add_v(17, 17, 19), add_x(20, 20, 64)]);
    }
    code.extend([str_q(16, 22, 0), str_q(17, 22, 16)]);
    code
}

fn run_sha256(data: &[u8]) -> Result<([u8; 32], u64, u64), Fault> {
    let blocks = padded_blocks(data);
    let code = sha256_program(blocks.len());
    let expected_retired = code.len() as u64 + 1;
    let execution = execute(
        &code,
        |machine| {
            let initial_state: [u32; 8] = [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ];
            for (index, value) in initial_state.into_iter().enumerate() {
                machine.store(STATE + (index * 4) as u64, 4, u64::from(value))?;
            }
            for (block, words) in blocks.iter().enumerate() {
                for (word, value) in words.iter().enumerate() {
                    machine.store(SCHEDULE + (block * 64 + word * 4) as u64, 4, u64::from(*value))?;
                }
            }
            for (index, value) in SHA256_K.into_iter().enumerate() {
                machine.store(KTABLE + (index * 4) as u64, 4, u64::from(value))?;
            }
            Ok(())
        },
        2,
    )?;
    let mut digest = [0_u8; 32];
    for (index, word) in lanes(execution.vectors[0])
        .into_iter()
        .chain(lanes(execution.vectors[1]))
        .enumerate()
    {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    Ok((digest, execution.retired, expected_retired))
}

#[test]
fn sha256_arm_block_loop_hashes_abc() -> Result<(), Fault> {
    let (actual, _, _) = run_sha256(b"abc")?;
    assert_eq!(actual.as_slice(), Sha256::digest(b"abc").as_slice());
    Ok(())
}

#[test]
fn sha256_arm_block_loop_hashes_4k_in_low_thousands_of_instructions() -> Result<(), Fault> {
    let page: Vec<u8> = (0..4096).map(|index| (index * 7 + 3) as u8).collect();
    let (actual, retired, expected_retired) = run_sha256(&page)?;
    assert_eq!(actual.as_slice(), Sha256::digest(&page).as_slice());
    assert_eq!(retired, expected_retired);
    assert!((1_000..10_000).contains(&retired), "retired {retired}");
    eprintln!("SHA256_4K_RETIRED={retired}");
    Ok(())
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
mod host_oracle {
    use std::arch::aarch64::uint32x4_t;
    use std::arch::asm;

    use super::*;

    fn words(value: u128) -> uint32x4_t {
        unsafe { std::mem::transmute(value) }
    }

    fn bits(value: uint32x4_t) -> u128 {
        unsafe { std::mem::transmute(value) }
    }

    macro_rules! host3 {
        ($name:ident, $instruction:literal) => {
            fn $name(x: u128, y: u128, z: u128) -> u128 {
                let mut output = words(x);
                unsafe {
                    asm!($instruction, inout("v0") output, in("v1") words(y), in("v2") words(z), options(nostack));
                }
                bits(output)
            }
        };
    }

    macro_rules! host2 {
        ($name:ident, $instruction:literal) => {
            fn $name(x: u128, y: u128) -> u128 {
                let mut output = words(x);
                unsafe {
                    asm!($instruction, inout("v0") output, in("v1") words(y), options(nostack));
                }
                bits(output)
            }
        };
    }

    macro_rules! host_sha1 {
        ($name:ident, $instruction:literal) => {
            fn $name(x: u128, e: u32, w: u128) -> u128 {
                let mut output = words(x);
                unsafe {
                    asm!($instruction, inout("v0") output, in("v1") e, in("v2") words(w), options(nostack));
                }
                bits(output)
            }
        };
    }

    host3!(sha256h, "sha256h q0, q1, v2.4s");
    host3!(sha256h2, "sha256h2 q0, q1, v2.4s");
    host2!(sha256su0, "sha256su0 v0.4s, v1.4s");
    host3!(sha256su1, "sha256su1 v0.4s, v1.4s, v2.4s");
    host_sha1!(sha1c, "sha1c q0, s1, v2.4s");
    host_sha1!(sha1p, "sha1p q0, s1, v2.4s");
    host_sha1!(sha1m, "sha1m q0, s1, v2.4s");
    host3!(sha1su0, "sha1su0 v0.4s, v1.4s, v2.4s");
    host2!(sha1su1, "sha1su1 v0.4s, v1.4s");

    fn sha1h(e: u32) -> u128 {
        let mut output = words(u128::MAX);
        unsafe {
            asm!("sha1h s0, s1", inout("v0") output, in("v1") e, options(nostack));
        }
        bits(output)
    }

    fn assert_emulator(op: u32, inputs: &[(u32, u128)], expected: u128) -> Result<(), Fault> {
        assert_eq!(run_vectors(op, inputs, 4)?, expected, "opcode {op:#010x}");
        Ok(())
    }

    #[test]
    fn native_sha_instructions_match_the_emulator() -> Result<(), Fault> {
        let mut random = 0x1234_5678;
        for _ in 0..8 {
            let x = random_vector(&mut random);
            let y = random_vector(&mut random);
            let z = random_vector(&mut random);
            let w = random_vector(&mut random);
            let e = next_random(&mut random);

            let expected = sha256_hash(x, y, w, true);
            assert_eq!(expected, sha256h(x, y, w));
            assert_emulator(sha3(SHA256H, 4, 5, 6), &[(4, x), (5, y), (6, w)], expected)?;

            let expected = sha256_hash(y, x, w, false);
            assert_eq!(expected, sha256h2(x, y, w));
            assert_emulator(sha3(SHA256H2, 4, 5, 6), &[(4, x), (5, y), (6, w)], expected)?;

            let expected = sha256_su0(x, y);
            assert_eq!(expected, sha256su0(x, y));
            assert_emulator(sha2reg(SHA256SU0, 4, 5), &[(4, x), (5, y)], expected)?;

            let expected = sha256_su1(x, y, z);
            assert_eq!(expected, sha256su1(x, y, z));
            assert_emulator(sha3(SHA256SU1, 4, 5, 6), &[(4, x), (5, y), (6, z)], expected)?;

            for (base, function, native) in [
                (
                    SHA1C,
                    choose as fn(u32, u32, u32) -> u32,
                    sha1c as fn(u128, u32, u128) -> u128,
                ),
                (SHA1P, parity, sha1p),
                (SHA1M, majority, sha1m),
            ] {
                let expected = sha1_hash(x, e, w, function);
                assert_eq!(expected, native(x, e, w));
                assert_emulator(sha3(base, 4, 5, 6), &[(4, x), (5, u128::from(e)), (6, w)], expected)?;
            }

            let expected = u128::from(rol(e, 30));
            assert_eq!(expected, sha1h(e));
            assert_emulator(
                sha2reg(SHA1H, 4, 5),
                &[(4, u128::from(e)), (5, u128::from(e))],
                expected,
            )?;

            let expected = sha1_su0(x, y, z);
            assert_eq!(expected, sha1su0(x, y, z));
            assert_emulator(sha3(SHA1SU0, 4, 5, 6), &[(4, x), (5, y), (6, z)], expected)?;

            let expected = sha1_su1(x, y);
            assert_eq!(expected, sha1su1(x, y));
            assert_emulator(sha2reg(SHA1SU1, 4, 5), &[(4, x), (5, y)], expected)?;
        }
        Ok(())
    }
}
