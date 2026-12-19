use crate::{Fault, Machine};

#[derive(Clone, Copy)]
pub(crate) enum Sha1Operation {
    Choose,
    Parity,
    Majority,
}

#[derive(Clone, Copy)]
pub(crate) enum AesOperation {
    Encrypt,
    Decrypt,
    MixColumns,
    InverseMixColumns,
}

fn gf_mul(left: u8, right: u8) -> u8 {
    let mut product = 0_u8;
    let mut multiplicand = left;
    let mut multiplier = right;
    for _ in 0..8 {
        let mask = 0_u8.wrapping_sub(multiplier & 1);
        product ^= multiplicand & mask;
        let high = multiplicand >> 7;
        multiplicand = (multiplicand << 1) ^ (0x1b & 0_u8.wrapping_sub(high));
        multiplier >>= 1;
    }
    product
}

fn gf_inv(value: u8) -> u8 {
    let square = |input: u8| gf_mul(input, input);
    let x2 = square(value);
    let x3 = gf_mul(x2, value);
    let x6 = square(x3);
    let x7 = gf_mul(x6, value);
    let x14 = square(x7);
    let x15 = gf_mul(x14, value);
    let x30 = square(x15);
    let x31 = gf_mul(x30, value);
    let x62 = square(x31);
    let x63 = gf_mul(x62, value);
    let x126 = square(x63);
    let x127 = gf_mul(x126, value);
    square(x127)
}

fn aes_affine(value: u8) -> u8 {
    value ^ value.rotate_left(1) ^ value.rotate_left(2) ^ value.rotate_left(3) ^ value.rotate_left(4) ^ 0x63
}

fn aes_inv_affine(value: u8) -> u8 {
    value.rotate_left(1) ^ value.rotate_left(3) ^ value.rotate_left(6)
}

fn aes_sbox(value: u8) -> u8 {
    aes_affine(gf_inv(value))
}

fn aes_inv_sbox(value: u8) -> u8 {
    gf_inv(aes_inv_affine(value) ^ 0x05)
}

fn aes_shift_rows(bytes: [u8; 16], inverse: bool) -> [u8; 16] {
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

fn aes_sub_bytes(bytes: [u8; 16], inverse: bool) -> [u8; 16] {
    bytes.map(|value| if inverse { aes_inv_sbox(value) } else { aes_sbox(value) })
}

fn aes_mix_column(column: [u8; 4], inverse: bool) -> [u8; 4] {
    if inverse {
        [
            gf_mul(column[0], 0x0e) ^ gf_mul(column[1], 0x0b) ^ gf_mul(column[2], 0x0d) ^ gf_mul(column[3], 0x09),
            gf_mul(column[0], 0x09) ^ gf_mul(column[1], 0x0e) ^ gf_mul(column[2], 0x0b) ^ gf_mul(column[3], 0x0d),
            gf_mul(column[0], 0x0d) ^ gf_mul(column[1], 0x09) ^ gf_mul(column[2], 0x0e) ^ gf_mul(column[3], 0x0b),
            gf_mul(column[0], 0x0b) ^ gf_mul(column[1], 0x0d) ^ gf_mul(column[2], 0x09) ^ gf_mul(column[3], 0x0e),
        ]
    } else {
        let total = column[0] ^ column[1] ^ column[2] ^ column[3];
        [
            column[0] ^ total ^ gf_mul(column[0] ^ column[1], 0x02),
            column[1] ^ total ^ gf_mul(column[1] ^ column[2], 0x02),
            column[2] ^ total ^ gf_mul(column[2] ^ column[3], 0x02),
            column[3] ^ total ^ gf_mul(column[3] ^ column[0], 0x02),
        ]
    }
}

fn aes_mix_columns(bytes: [u8; 16], inverse: bool) -> [u8; 16] {
    let mut result = [0_u8; 16];
    for column in 0..4 {
        let offset = column * 4;
        let mixed = aes_mix_column(
            [bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]],
            inverse,
        );
        result[offset..offset + 4].copy_from_slice(&mixed);
    }
    result
}

fn aes_encrypt_round(state: u128, key: u128) -> u128 {
    let mixed = (state ^ key).to_le_bytes();
    u128::from_le_bytes(aes_sub_bytes(aes_shift_rows(mixed, false), false))
}

fn aes_decrypt_round(state: u128, key: u128) -> u128 {
    let mixed = (state ^ key).to_le_bytes();
    u128::from_le_bytes(aes_sub_bytes(aes_shift_rows(mixed, true), true))
}

fn poly_mul(left: u128, right: u128, bits: u32) -> u128 {
    let mut product = 0_u128;
    for bit in 0..bits {
        let mask = 0_u128.wrapping_sub((right >> bit) & 1);
        product ^= (left << bit) & mask;
    }
    product
}

fn lanes(value: u128) -> [u32; 4] {
    [
        value as u32,
        (value >> 32) as u32,
        (value >> 64) as u32,
        (value >> 96) as u32,
    ]
}

fn vector(lanes: [u32; 4]) -> u128 {
    lanes
        .into_iter()
        .enumerate()
        .fold(0_u128, |value, (lane, word)| value | (u128::from(word) << (lane * 32)))
}

fn choose(x: u32, y: u32, z: u32) -> u32 {
    ((y ^ z) & x) ^ z
}

fn majority(x: u32, y: u32, z: u32) -> u32 {
    (x & y) | ((x | y) & z)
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

impl Machine {
    pub(crate) fn pmull(&mut self, op: u32) -> Result<(), Fault> {
        let size = (op >> 22) & 3;
        if size != 0 && size != 3 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let destination = (op & 31) as usize;
        let left = self.cpu.vectors[((op >> 5) & 31) as usize];
        let right = self.cpu.vectors[((op >> 16) & 31) as usize];
        let offset = ((op >> 30) & 1) * 64;
        self.cpu.vectors[destination] = if size == 3 {
            poly_mul(
                (left >> offset) & u128::from(u64::MAX),
                (right >> offset) & u128::from(u64::MAX),
                64,
            )
        } else {
            let lhs = (left >> offset).to_le_bytes();
            let rhs = (right >> offset).to_le_bytes();
            let mut result = [0_u8; 16];
            for lane in 0..8 {
                let product = poly_mul(u128::from(lhs[lane]), u128::from(rhs[lane]), 8) as u16;
                result[lane * 2..lane * 2 + 2].copy_from_slice(&product.to_le_bytes());
            }
            u128::from_le_bytes(result)
        };
        Ok(())
    }

    pub(crate) fn aes(&mut self, op: u32, operation: AesOperation) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let destination = (op & 31) as usize;
        let source = self.cpu.vectors[((op >> 5) & 31) as usize];
        let state = self.cpu.vectors[destination];
        self.cpu.vectors[destination] = match operation {
            AesOperation::Encrypt => aes_encrypt_round(state, source),
            AesOperation::Decrypt => aes_decrypt_round(state, source),
            AesOperation::MixColumns => u128::from_le_bytes(aes_mix_columns(source.to_le_bytes(), false)),
            AesOperation::InverseMixColumns => u128::from_le_bytes(aes_mix_columns(source.to_le_bytes(), true)),
        };
        Ok(())
    }

    pub(crate) fn sha256_hash(&mut self, op: u32, part1: bool) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let d = (op & 31) as usize;
        let n = ((op >> 5) & 31) as usize;
        let m = ((op >> 16) & 31) as usize;
        let mut x = lanes(if part1 {
            self.cpu.vectors[d]
        } else {
            self.cpu.vectors[n]
        });
        let mut y = lanes(if part1 {
            self.cpu.vectors[n]
        } else {
            self.cpu.vectors[d]
        });
        let w = lanes(self.cpu.vectors[m]);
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
        self.cpu.vectors[d] = vector(if part1 { x } else { y });
        Ok(())
    }

    pub(crate) fn sha256_su0(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let d = (op & 31) as usize;
        let x = lanes(self.cpu.vectors[d]);
        let y = lanes(self.cpu.vectors[((op >> 5) & 31) as usize]);
        let t = [x[1], x[2], x[3], y[0]];
        self.cpu.vectors[d] = vector(std::array::from_fn(|lane| small_sigma0(t[lane]).wrapping_add(x[lane])));
        Ok(())
    }

    pub(crate) fn sha256_su1(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let d = (op & 31) as usize;
        let x = lanes(self.cpu.vectors[d]);
        let y = lanes(self.cpu.vectors[((op >> 5) & 31) as usize]);
        let z = lanes(self.cpu.vectors[((op >> 16) & 31) as usize]);
        let t0 = [y[1], y[2], y[3], z[0]];
        let mut result = [0_u32; 4];
        result[0] = small_sigma1(z[2]).wrapping_add(x[0]).wrapping_add(t0[0]);
        result[1] = small_sigma1(z[3]).wrapping_add(x[1]).wrapping_add(t0[1]);
        result[2] = small_sigma1(result[0]).wrapping_add(x[2]).wrapping_add(t0[2]);
        result[3] = small_sigma1(result[1]).wrapping_add(x[3]).wrapping_add(t0[3]);
        self.cpu.vectors[d] = vector(result);
        Ok(())
    }

    pub(crate) fn sha1_hash(&mut self, op: u32, operation: Sha1Operation) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let d = (op & 31) as usize;
        let mut x = lanes(self.cpu.vectors[d]);
        let mut y = self.cpu.vectors[((op >> 5) & 31) as usize] as u32;
        let w = lanes(self.cpu.vectors[((op >> 16) & 31) as usize]);
        for word in w {
            let t = match operation {
                Sha1Operation::Choose => choose(x[1], x[2], x[3]),
                Sha1Operation::Parity => x[1] ^ x[2] ^ x[3],
                Sha1Operation::Majority => majority(x[1], x[2], x[3]),
            };
            y = y.wrapping_add(x[0].rotate_left(5)).wrapping_add(t).wrapping_add(word);
            x[1] = x[1].rotate_left(30);
            let next_x = [y, x[0], x[1], x[2]];
            let next_y = x[3];
            x = next_x;
            y = next_y;
        }
        self.cpu.vectors[d] = vector(x);
        Ok(())
    }

    pub(crate) fn sha1h(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let value = self.cpu.vectors[((op >> 5) & 31) as usize] as u32;
        self.cpu.vectors[(op & 31) as usize] = u128::from(value.rotate_left(30));
        Ok(())
    }

    pub(crate) fn sha1_su0(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let d = (op & 31) as usize;
        let x = lanes(self.cpu.vectors[d]);
        let y = lanes(self.cpu.vectors[((op >> 5) & 31) as usize]);
        let z = lanes(self.cpu.vectors[((op >> 16) & 31) as usize]);
        let t = [x[2], x[3], y[0], y[1]];
        self.cpu.vectors[d] = vector(std::array::from_fn(|lane| t[lane] ^ x[lane] ^ z[lane]));
        Ok(())
    }

    pub(crate) fn sha1_su1(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let d = (op & 31) as usize;
        let x = lanes(self.cpu.vectors[d]);
        let y = lanes(self.cpu.vectors[((op >> 5) & 31) as usize]);
        let t = [x[0] ^ y[1], x[1] ^ y[2], x[2] ^ y[3], x[3]];
        self.cpu.vectors[d] = vector([
            t[0].rotate_left(1),
            t[1].rotate_left(1),
            t[2].rotate_left(1),
            t[3].rotate_left(1) ^ t[0].rotate_left(2),
        ]);
        Ok(())
    }
}
