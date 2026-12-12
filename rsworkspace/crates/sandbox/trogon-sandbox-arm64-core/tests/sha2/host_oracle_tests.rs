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
