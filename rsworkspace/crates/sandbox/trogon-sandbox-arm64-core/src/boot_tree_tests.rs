#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a device tree that cannot be parsed must fail the test"
)]

use crate::{Fault, Machine};

fn kernel() -> Vec<u8> {
    let mut kernel = [0_u8; 64];
    kernel[16..24].copy_from_slice(&64_u64.to_le_bytes());
    kernel[56..60].copy_from_slice(b"ARM\x64");
    kernel.to_vec()
}

fn boot_with(seed: &[u8]) -> Result<Machine, Fault> {
    let mut machine = Machine::boot(&kernel(), 1)?;
    machine.boot_data(&[0], false, b"", seed, 64)?;
    Ok(machine)
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("fdt word"))
}

fn chosen_property<'a>(tree: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let struct_off = be32(tree, 8) as usize;
    let strings_off = be32(tree, 12) as usize;
    let mut at = struct_off;
    let mut depth = 0_u32;
    let mut in_chosen = false;
    loop {
        let token = be32(tree, at);
        at += 4;
        match token {
            1 => {
                let start = at;
                while tree[at] != 0 {
                    at += 1;
                }
                let node = std::str::from_utf8(&tree[start..at]).expect("node name");
                at = (at + 4) & !3;
                depth += 1;
                in_chosen = depth == 2 && node == "chosen";
            }
            2 => {
                depth = depth.saturating_sub(1);
                if depth < 2 {
                    in_chosen = false;
                }
            }
            3 => {
                let len = be32(tree, at) as usize;
                let name_off = be32(tree, at + 4) as usize;
                at += 8;
                let value = &tree[at..at + len];
                at = (at + len + 3) & !3;
                let key_start = strings_off + name_off;
                let mut key_end = key_start;
                while tree[key_end] != 0 {
                    key_end += 1;
                }
                let key = std::str::from_utf8(&tree[key_start..key_end]).expect("property name");
                if in_chosen && key == name {
                    return Some(value);
                }
            }
            9 => return None,
            _ => panic!("unexpected fdt token"),
        }
    }
}

fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a == b)
}

#[test]
fn thirty_two_byte_linux_seed_writes_rng_seed_only() {
    let seed = [0xA5_u8; 32];
    let machine = boot_with(&seed).expect("linux seed");
    let dt = usize::try_from(machine.cpu.regs[0] - machine.base).expect("dt offset");
    let tree = &machine.ram[dt..];
    let rng = chosen_property(tree, "rng-seed").expect("rng-seed");
    assert_eq!(rng.len(), 32);
    assert!(same_bytes(rng, &seed));
    assert!(chosen_property(tree, "random-seed").is_none());
}

#[test]
fn darwin_seed_writes_independent_xnu_random_seed() {
    let mut seed = [0_u8; 288];
    seed[..32].fill(0x11);
    seed[32..].fill(0x22);
    let machine = boot_with(&seed).expect("darwin seed");
    let dt = usize::try_from(machine.cpu.regs[0] - machine.base).expect("dt offset");
    let tree = &machine.ram[dt..];
    let rng = chosen_property(tree, "rng-seed").expect("rng-seed");
    let xnu = chosen_property(tree, "random-seed").expect("random-seed");
    assert_eq!(rng.len(), 32);
    assert_eq!(xnu.len(), 256);
    assert!(same_bytes(rng, &seed[..32]));
    assert!(same_bytes(xnu, &seed[32..]));
    assert!(!same_bytes(rng, &xnu[..32]));
}

#[test]
fn malformed_or_missing_darwin_seed_fails_closed() {
    assert!(boot_with(&[]).is_err());
    assert!(boot_with(&[0x11; 31]).is_err());
    assert!(boot_with(&[0x11; 33]).is_err());
    assert!(boot_with(&[0x11; 256]).is_err());
    assert!(boot_with(&[0x11; 287]).is_err());
    assert!(boot_with(&[0x11; 289]).is_err());
    let mut zero_xnu = [0x11_u8; 288];
    zero_xnu[32..].fill(0);
    assert!(boot_with(&zero_xnu).is_err());
}

#[test]
fn all_zero_linux_seed_keeps_existing_length_check() {
    let machine = boot_with(&[0; 32]).expect("linux length still accepted");
    let dt = usize::try_from(machine.cpu.regs[0] - machine.base).expect("dt offset");
    let rng = chosen_property(&machine.ram[dt..], "rng-seed").expect("rng-seed");
    assert_eq!(rng.len(), 32);
    assert!(chosen_property(&machine.ram[dt..], "random-seed").is_none());
}
