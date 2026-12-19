use super::super::*;

impl Machine {
    pub(super) fn execute_dp_reg(&mut self, decoded: Decoded, pc: u64, op: u32, next: u64) -> Result<u64, Fault> {
        let Decoded {
            dst,
            src,
            other,
            width,
            mask,
            ..
        } = decoded;
        let (dst, src, other, width) = (usize::from(dst), usize::from(src), usize::from(other), u32::from(width));
        let bad = || Fault::Instruction { pc, op };
        match op {
            _ if op & 0xff60_fc00 == 0x9b40_7c00 => {
                let a = self.cpu.read(src, false);
                let b = self.cpu.read(other, false);
                let high = if op & (1 << 23) == 0 {
                    ((i128::from(a as i64) * i128::from(b as i64)) >> 64) as u64
                } else {
                    ((u128::from(a) * u128::from(b)) >> 64) as u64
                };
                self.cpu.write(dst, false, high);
            }
            _ if op & 0xff60_0000 == 0x9b20_0000 => {
                let a = self.cpu.read(src, false) as u32;
                let b = self.cpu.read(other, false) as u32;
                let product = if op & (1 << 23) == 0 {
                    (i64::from(a as i32) * i64::from(b as i32)) as u64
                } else {
                    u64::from(a) * u64::from(b)
                };
                let acc = self.cpu.read(((op >> 10) & 31) as usize, false);
                let value = if op & (1 << 15) != 0 {
                    acc.wrapping_sub(product)
                } else {
                    acc.wrapping_add(product)
                };
                self.cpu.write(dst, false, value);
            }
            _ if op & 0x3fe0_0410 == 0x3a40_0000 => {
                if self.cpu.condition((op >> 12) & 15) {
                    let rhs = if op & (1 << 11) != 0 {
                        other as u64
                    } else {
                        self.cpu.read(other, false)
                    };
                    self.cpu
                        .arithmetic(self.cpu.read(src, false), rhs, op & (1 << 30) != 0, true, width);
                } else {
                    self.cpu.flags = (op & 15) as u8;
                }
            }
            _ if op & 0x1fe0_fc00 == 0x1a00_0000 => {
                let rhs = self.cpu.read(other, false);
                let rhs = if op & (1 << 30) != 0 { !rhs } else { rhs };
                let value = self.cpu.add_with_carry(
                    self.cpu.read(src, false),
                    rhs,
                    self.cpu.flags & 2 != 0,
                    op & (1 << 29) != 0,
                    width,
                );
                self.cpu.write(dst, false, value);
            }
            _ if op & 0x1fe0_0000 == 0x0b20_0000 => {
                let shift = (op >> 10) & 7;
                if shift > 4 {
                    return Err(bad());
                }
                let option = (op >> 13) & 7;
                let bits = 8u32 << (option & 3);
                let raw = self.cpu.read(other, false) & (u64::MAX >> (64 - bits));
                let rhs = if option & 4 != 0 { extend(raw, bits) } else { raw };
                let flags = op & (1 << 29) != 0;
                let result = self.cpu.arithmetic(
                    self.cpu.read(src, true),
                    rhs << shift,
                    op & (1 << 30) != 0,
                    flags,
                    width,
                );
                self.cpu.write(dst, !flags, result);
            }
            _ if op & 0x7fff_fc00 == 0x5ac0_0000 => {
                let value = self.cpu.read(src, false);
                let result = if width == 32 {
                    u64::from((value as u32).reverse_bits())
                } else {
                    value.reverse_bits()
                };
                self.cpu.write(dst, false, result);
            }
            _ if matches!(op & 0x7fff_fc00, 0x5ac0_0400 | 0x5ac0_0800 | 0x5ac0_0c00) => {
                let lane = 1usize << ((op >> 10) & 3);
                if lane > width as usize / 8 {
                    return Err(bad());
                }
                let mut bytes = self.cpu.read(src, false).to_le_bytes();
                for group in bytes.chunks_exact_mut(lane) {
                    group.reverse();
                }
                self.cpu.write(dst, false, u64::from_le_bytes(bytes) & mask);
            }
            _ if matches!(op & 0x7fff_fc00, 0x5ac0_1000 | 0x5ac0_1400) => {
                let mut value = self.cpu.read(src, false) & mask;
                let signed = op & (1 << 10) != 0;
                if signed && value >> (width - 1) != 0 {
                    value ^= mask;
                }
                let count = if width == 32 {
                    (value as u32).leading_zeros()
                } else {
                    value.leading_zeros()
                };
                self.cpu.write(dst, false, u64::from(count - u32::from(signed)));
            }
            _ if op & 0x3fe0_0800 == 0x1a80_0000 => {
                let a = self.cpu.read(src, false);
                let mut b = self.cpu.read(other, false);
                if op & (1 << 30) != 0 {
                    b = !b;
                }
                if op & (1 << 10) != 0 {
                    b = b.wrapping_add(1);
                }
                self.cpu.write(
                    dst,
                    false,
                    (if self.cpu.condition((op >> 12) & 15) { a } else { b }) & mask,
                );
            }
            _ if op & 0x7fe0_0000 == 0x1b00_0000 => {
                let product = self.cpu.read(src, false).wrapping_mul(self.cpu.read(other, false));
                let ra = self.cpu.read(((op >> 10) & 31) as usize, false);
                let value = if op & (1 << 15) != 0 {
                    ra.wrapping_sub(product)
                } else {
                    ra.wrapping_add(product)
                };
                self.cpu.write(dst, false, value & mask);
            }
            _ if op & 0x7fe0_f800 == 0x1ac0_0800 => {
                let a = self.cpu.read(src, false) & mask;
                let b = self.cpu.read(other, false) & mask;
                let value = if b == 0 {
                    0
                } else if op & (1 << 10) == 0 {
                    a / b
                } else {
                    (extend(a, width) as i64).wrapping_div(extend(b, width) as i64) as u64
                };
                self.cpu.write(dst, false, value & mask);
            }
            _ => return Err(bad()),
        }
        Ok(next)
    }
}
