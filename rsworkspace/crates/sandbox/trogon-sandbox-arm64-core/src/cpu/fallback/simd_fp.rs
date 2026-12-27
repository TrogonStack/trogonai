use super::super::*;

impl Machine {
    pub(super) fn execute_simd_fp(&mut self, decoded: Decoded, pc: u64, op: u32, next: u64) -> Result<u64, Fault> {
        let Decoded { dst, src, mask, .. } = decoded;
        let (dst, src) = (usize::from(dst), usize::from(src));
        let bad = || Fault::Instruction { pc, op };
        match op {
            _ if matches!(op & 0xbf20_bc00, 0x0e00_1800 | 0x0e00_2800 | 0x0e00_3800) => self.permute_vector(op)?,
            _ if op & 0x9f3f_fc00 == 0x0e20_0800 => self.rev64_vector(op)?,
            _ if op & 0x9fe0_fc00 == 0x0e80_9400 => self.dot_product_vector(op)?,
            _ if op & 0x9fbf_fc00 == 0x0ea0_f800 => self.vector_float_sign(op)?,
            _ if op & 0xbfff_fc00 == 0x0e20_5800 => self.count_vector_bits(op)?,
            _ if op & 0xbfff_fc00 == 0x2e20_5800 => self.invert_vector_bits(op)?,
            _ if op & 0x9f3f_fc00 == 0x0e20_6800 => self.accumulate_pairwise_long(op)?,
            _ if op & 0xffff_fc00 == 0x5ef1_b800 || op & 0x9f20_fc00 == 0x0e20_bc00 => self.pairwise_add(op)?,
            _ if op & 0xbf3f_fc00 == 0x0e21_2800 => self.narrow_vector(op)?,
            _ if op & 0x9f3f_fc00 == 0x0e20_b800 || op & 0xdfff_fc00 == 0x5ee0_b800 => self.integer_sign(op)?,
            _ if matches!(op & 0x9f20_fc00, 0x0e20_1000 | 0x0e20_3000) => self.wide_arithmetic(op)?,
            _ if matches!(op & 0x9f20_fc00, 0x0e20_0000 | 0x0e20_8000 | 0x0e20_a000 | 0x0e20_c000) => {
                self.widen_arithmetic(op)?;
            }
            _ if op & 0xbf20_fc00 == 0x0e20_9c00 => self.vector_integer(op)?,
            _ if op & 0x9f20_fc00 == 0x0e20_9400 => self.vector_integer(op)?,
            _ if matches!(op & 0xffbf_fc00, 0x1e20_4000 | 0x1e20_c000 | 0x1e21_4000) => self.scalar_float_unary(op)?,
            _ if op & 0xffbf_fc00 == 0x1e21_c000 => self.scalar_sqrt(op)?,
            _ if matches!(op & 0xffff_fc00, 0x1e22_c000 | 0x1e62_4000) => self.scalar_precision(op)?,
            _ if op & 0xffa0_1fe0 == 0x1e20_1000 => self.scalar_float_immediate(op)?,
            _ if op & 0x7fbe_fc00 == 0x1e22_0000 => self.integer_to_float(op)?,
            _ if op & 0x7f3e_fc00 == 0x1e38_0000 => self.float_to_integer(op)?,
            _ if op & 0xff80_0000 == 0x1f00_0000 => self.scalar_fused(op)?,
            _ if op & 0xdfbf_fc00 == 0x5e21_d800 || op & 0x9fbf_fc00 == 0x0e21_d800 => {
                self.simd_float_lanes(op, crate::simd::FloatLanes::ConvertInteger)?
            }
            _ if op & 0xbfa0_fc00 == 0x2e20_dc00 => self.simd_float_lanes(op, crate::simd::FloatLanes::Multiply)?,
            _ if op & 0xffa0_fc00 == 0x7ea0_d400 => {
                self.simd_float_lanes(op, crate::simd::FloatLanes::AbsoluteDifference)?
            }
            _ if op & 0xffa0_0c00 == 0x1e20_0c00 => self.scalar_select(op)?,
            _ if op & 0xffa0_0c00 == 0x1e20_0400 => self.scalar_conditional_compare(op)?,
            _ if op & 0xffa0_fc07 == 0x1e20_2000 => self.scalar_compare(op)?,
            _ if matches!(op & 0xffa0_fc00, 0x1e20_0800 | 0x1e20_1800 | 0x1e20_2800 | 0x1e20_3800) => {
                self.scalar_arithmetic(op)?
            }
            _ if matches!(
                op & 0x9f20_fc00,
                0x0e20_3400 | 0x0e20_3c00 | 0x0e20_6400 | 0x0e20_6c00 | 0x0e20_8400 | 0x0e20_8c00
            ) =>
            {
                self.vector_integer(op)?
            }
            _ if matches!(
                op & 0xffff_fc00,
                0x1e26_0000 | 0x1e27_0000 | 0x9e66_0000 | 0x9e67_0000 | 0x9eae_0000 | 0x9eaf_0000
            ) =>
            {
                self.cpu.require_simd()?;
                let high = op & (1 << 19) != 0;
                if op & (1 << 16) == 0 {
                    let value = self.cpu.vectors[src] >> if high { 64 } else { 0 };
                    self.cpu.write(dst, false, value as u64 & mask);
                } else {
                    let value = u128::from(self.cpu.read(src, false) & mask);
                    self.cpu.vectors[dst] = if high {
                        (self.cpu.vectors[dst] & u128::from(u64::MAX)) | (value << 64)
                    } else {
                        value
                    };
                }
            }
            _ if matches!(
                op & 0xbf3f_fc00,
                0x0e20_8800 | 0x2e20_8800 | 0x0e20_9800 | 0x2e20_9800 | 0x0e20_a800
            ) =>
            {
                self.vector_integer(op)?
            }
            _ if matches!(op & 0xbfe0_fc00, 0x0e00_2c00 | 0x0e00_3c00)
                || op & 0xffe0_fc00 == 0x4e00_1c00
                || op & 0xffe0_8400 == 0x6e00_0400 =>
            {
                self.copy_lane(op)?
            }
            _ if matches!(op & 0x9f3f_fc00, 0x0e30_a800 | 0x0e31_a800) || op & 0xbf3f_fc00 == 0x0e31_b800 => {
                self.reduce_vector(op)?
            }
            _ if op & 0xbfe0_8c00 == 0x0e00_0000 => self.table_lookup(op)?,
            _ if op & 0x9f80_fc00 == 0x0f00_a400 => self.widen_shift(op)?,
            _ if op & 0x0078_0000 != 0
                && (matches!(
                    op & 0x9f80_fc00,
                    0x0f00_0400 | 0x0f00_1400 | 0x0f00_2400 | 0x0f00_3400 | 0x0f00_4400 | 0x0f00_5400
                ) || op & 0xff80_fc00 == 0x5f00_5400) =>
            {
                self.shift_immediate(op)?
            }
            _ if op & 0x0078_0000 != 0 && op & 0xbf80_fc00 == 0x0f00_8400 => self.shrn_vector(op)?,
            _ if op & 0xbfe0_8400 == 0x2e00_0000 => self.extract_vector(op)?,
            _ if op & 0x9f20_fc00 == 0x0e20_1c00 => self.vector_logic(op)?,
            _ if op & 0x9f20_fc00 == 0x0e20_4400 => self.shift_vector(op)?,
            _ if op & 0xbf20_fc00 == 0x0e20_e000 => self.pmull(op)?,
            _ if op & 0xffff_fc00 == 0x4e28_4800 => self.aes(op, crate::simd::AesOperation::Encrypt)?,
            _ if op & 0xffff_fc00 == 0x4e28_5800 => self.aes(op, crate::simd::AesOperation::Decrypt)?,
            _ if op & 0xffff_fc00 == 0x4e28_6800 => self.aes(op, crate::simd::AesOperation::MixColumns)?,
            _ if op & 0xffff_fc00 == 0x4e28_7800 => self.aes(op, crate::simd::AesOperation::InverseMixColumns)?,
            _ if op & 0xffe0_fc00 == 0x5e00_0000 => self.sha1_hash(op, crate::simd::Sha1Operation::Choose)?,
            _ if op & 0xffe0_fc00 == 0x5e00_1000 => self.sha1_hash(op, crate::simd::Sha1Operation::Parity)?,
            _ if op & 0xffe0_fc00 == 0x5e00_2000 => self.sha1_hash(op, crate::simd::Sha1Operation::Majority)?,
            _ if op & 0xffe0_fc00 == 0x5e00_3000 => self.sha1_su0(op)?,
            _ if op & 0xffe0_fc00 == 0x5e00_4000 => self.sha256_hash(op, true)?,
            _ if op & 0xffe0_fc00 == 0x5e00_5000 => self.sha256_hash(op, false)?,
            _ if op & 0xffe0_fc00 == 0x5e00_6000 => self.sha256_su1(op)?,
            _ if op & 0xffff_fc00 == 0x5e28_0800 => self.sha1h(op)?,
            _ if op & 0xffff_fc00 == 0x5e28_1800 => self.sha1_su1(op)?,
            _ if op & 0xffff_fc00 == 0x5e28_2800 => self.sha256_su0(op)?,
            _ if matches!(op & 0xbfe0_fc00, 0x0e00_0c00 | 0x0e00_0400) || op & 0xffe0_fc00 == 0x5e00_0400 => {
                let imm5 = (op >> 16) & 31;
                let size = imm5.trailing_zeros();
                let wide = op & (1 << 30) != 0;
                if size > 3 || (size == 3 && !wide) {
                    return Err(bad());
                }
                self.cpu.require_simd()?;
                let lane_bits = 8 << size;
                let lane_mask = (1u128 << lane_bits) - 1;
                let source = if op & (1 << 11) != 0 {
                    u128::from(self.cpu.read(src, false))
                } else {
                    self.cpu.vectors[src] >> ((imm5 >> (size + 1)) * lane_bits)
                };
                let bits = if op & (1 << 28) != 0 {
                    lane_bits
                } else if wide {
                    128
                } else {
                    64
                };
                let mut result = 0;
                for shift in (0..bits).step_by(lane_bits as usize) {
                    result |= (source & lane_mask) << shift;
                }
                self.cpu.vectors[dst] = result;
            }
            _ if op & 0x9ff8_0c00 == 0x0f00_0400 => {
                let cmode = (op >> 12) & 15;
                let inverted = op & (1 << 29) != 0;
                let byte = u64::from(((op >> 16) & 7) << 5 | ((op >> 5) & 31));
                let (bits, value) = match cmode {
                    0..=7 => (32, byte << ((cmode >> 1) * 8)),
                    8..=11 => (16, byte << (((cmode >> 1) & 1) * 8)),
                    12 => (32, (byte << 8) | 255),
                    13 => (32, (byte << 16) | 65535),
                    14 if !inverted => (8, byte),
                    14 => {
                        let mut value = 0;
                        for i in 0..8 {
                            if byte & (1 << i) != 0 {
                                value |= 255u64 << (i * 8);
                            }
                        }
                        (64, value)
                    }
                    15 if !inverted => (32, crate::float::RawFloat::from_immediate(byte as u8, false).bits()),
                    15 if op & (1 << 30) != 0 => (64, crate::float::RawFloat::from_immediate(byte as u8, true).bits()),
                    _ => return Err(bad()),
                };
                self.cpu.require_simd()?;
                let mut pattern = 0u128;
                for i in (0..128).step_by(bits) {
                    pattern |= u128::from(value) << i;
                }
                let combine = cmode < 12 && cmode & 1 == 1;
                let result = if combine {
                    if inverted {
                        self.cpu.vectors[dst] & !pattern
                    } else {
                        self.cpu.vectors[dst] | pattern
                    }
                } else if cmode < 14 && inverted {
                    !pattern
                } else {
                    pattern
                };
                self.cpu.vectors[dst] = if op & (1 << 30) != 0 {
                    result
                } else {
                    result & u128::from(u64::MAX)
                };
            }
            _ => return Err(bad()),
        }
        Ok(next)
    }
}
