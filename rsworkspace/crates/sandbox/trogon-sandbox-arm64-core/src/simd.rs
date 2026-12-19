mod crypto;

use crate::float::{Arithmetic, ComparisonMode, Control, RawFloat, RawInteger};
use crate::{
    Fault, Machine,
    mmu::{DataAccess, DataKind},
};
pub(crate) use crypto::{AesOperation, Sha1Operation};

fn extend_element(value: u128, bits: usize, signed: bool) -> i128 {
    if signed && value & (1 << (bits - 1)) != 0 {
        value as i128 - (1i128 << bits)
    } else {
        value as i128
    }
}

impl Machine {
    pub(crate) fn integer_to_float(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let input = self.cpu.read(((op >> 5) & 31) as usize, false);
        let integer = match (op >> 31 != 0, op & (1 << 16) != 0) {
            (false, false) => RawInteger::Signed32(input as i32),
            (false, true) => RawInteger::Unsigned32(input as u32),
            (true, false) => RawInteger::Signed64(input as i64),
            (true, true) => RawInteger::Unsigned64(input),
        };
        let precision = if op & (1 << 22) == 0 {
            RawFloat::Single(0)
        } else {
            RawFloat::Double(0)
        };
        let result = precision.convert_integer(integer, Control::from_fpcr(self.cpu.fpcr));
        self.cpu.vectors[(op & 31) as usize] = u128::from(result.value.bits());
        self.cpu.fpsr |= result.exceptions.bits();
        Ok(())
    }

    pub(crate) fn float_to_integer(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let kind = (op >> 22) & 3;
        if kind > 1 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        let bits = self.cpu.vectors[((op >> 5) & 31) as usize];
        let signed = op & (1 << 16) == 0;
        let wide = op >> 31 != 0;
        let source = if kind == 0 {
            RawFloat::Single(bits as u32)
        } else {
            RawFloat::Double(bits as u64)
        };
        let (result, exceptions) = source.convert_to_integer(signed, wide, Control::from_fpcr(self.cpu.fpcr));
        self.cpu.write((op & 31) as usize, false, result);
        self.cpu.fpsr |= exceptions.bits();
        Ok(())
    }

    pub(crate) fn simd_scalar_integer_to_float(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let double = op & (1 << 22) != 0;
        let integer = match (double, op & (1 << 29) != 0) {
            (false, false) => RawInteger::Signed32(input as i32),
            (false, true) => RawInteger::Unsigned32(input as u32),
            (true, false) => RawInteger::Signed64(input as i64),
            (true, true) => RawInteger::Unsigned64(input as u64),
        };
        let precision = if double {
            RawFloat::Double(0)
        } else {
            RawFloat::Single(0)
        };
        let result = precision.convert_integer(integer, Control::from_fpcr(self.cpu.fpcr));
        self.cpu.vectors[(op & 31) as usize] = u128::from(result.value.bits());
        self.cpu.fpsr |= result.exceptions.bits();
        Ok(())
    }

    pub(crate) fn scalar_fused(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let operand = |index: usize| {
            let bits = self.cpu.vectors[index];
            if op & (1 << 22) == 0 {
                RawFloat::Single(bits as u32)
            } else {
                RawFloat::Double(bits as u64)
            }
        };
        let negate_product = (op & (1 << 21) != 0) != (op & (1 << 15) != 0);
        let negate_addend = op & (1 << 21) != 0;
        let result = operand(((op >> 5) & 31) as usize).fused_multiply_add(
            operand(((op >> 16) & 31) as usize),
            operand(((op >> 10) & 31) as usize),
            negate_product,
            negate_addend,
            Control::from_fpcr(self.cpu.fpcr),
        );
        self.cpu.vectors[(op & 31) as usize] = u128::from(result.value.bits());
        self.cpu.fpsr |= result.exceptions.bits();
        Ok(())
    }

    pub(crate) fn scalar_select(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let source = if self.cpu.condition((op >> 12) & 15) {
            (op >> 5) & 31
        } else {
            (op >> 16) & 31
        };
        let width = 32 << ((op >> 22) & 1);
        self.cpu.vectors[(op & 31) as usize] = self.cpu.vectors[source as usize] & ((1_u128 << width) - 1);
        Ok(())
    }

    pub(crate) fn scalar_conditional_compare(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        if self.cpu.condition((op >> 12) & 15) {
            self.compare_scalar_operands(op, false);
        } else {
            self.cpu.flags = (op & 15) as u8;
        }
        Ok(())
    }

    pub(crate) fn scalar_compare(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        self.compare_scalar_operands(op, op & 8 != 0);
        Ok(())
    }

    fn compare_scalar_operands(&mut self, op: u32, zero: bool) {
        let raw = |bits: u128| {
            if op & (1 << 22) == 0 {
                RawFloat::Single(bits as u32)
            } else {
                RawFloat::Double(bits as u64)
            }
        };
        let left = raw(self.cpu.vectors[((op >> 5) & 31) as usize]);
        let right = raw(if zero {
            0
        } else {
            self.cpu.vectors[((op >> 16) & 31) as usize]
        });
        let mode = if op & 16 == 0 {
            ComparisonMode::Quiet
        } else {
            ComparisonMode::Signaling
        };
        let result = left.compare(right, mode, Control::from_fpcr(self.cpu.fpcr));
        self.cpu.flags = result.relation.nzcv();
        self.cpu.fpsr |= result.exceptions.bits();
    }

    pub(crate) fn scalar_arithmetic(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let operand = |index| {
            let bits = self.cpu.vectors[index];
            if op & (1 << 22) == 0 {
                RawFloat::Single(bits as u32)
            } else {
                RawFloat::Double(bits as u64)
            }
        };
        let operation = match (op >> 12) & 3 {
            0 => Arithmetic::Multiply,
            1 => Arithmetic::Divide,
            2 => Arithmetic::Add,
            _ => Arithmetic::Subtract,
        };
        let result = operand(((op >> 5) & 31) as usize).arithmetic(
            operand(((op >> 16) & 31) as usize),
            operation,
            Control::from_fpcr(self.cpu.fpcr),
        );
        self.cpu.vectors[(op & 31) as usize] = u128::from(result.value.bits());
        self.cpu.fpsr |= result.exceptions.bits();
        Ok(())
    }

    pub(crate) fn scalar_precision(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let (source, dest) = match op & 0xffff_fc00 {
            0x1e22_c000 => (RawFloat::Single(input as u32), RawFloat::Double(0)),
            0x1e62_4000 => (RawFloat::Double(input as u64), RawFloat::Single(0)),
            _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
        };
        let result = source.convert_precision(dest, Control::from_fpcr(self.cpu.fpcr));
        self.cpu.vectors[(op & 31) as usize] = u128::from(result.value.bits());
        self.cpu.fpsr |= result.exceptions.bits();
        Ok(())
    }

    pub(crate) fn scalar_sqrt(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let raw = if op & (1 << 22) == 0 {
            crate::float::RawFloat::Single(input as u32)
        } else {
            crate::float::RawFloat::Double(input as u64)
        };
        let result = raw.sqrt(crate::float::Control::from_fpcr(self.cpu.fpcr));
        self.cpu.vectors[(op & 31) as usize] = u128::from(result.value.bits());
        self.cpu.fpsr |= result.exceptions.bits();
        Ok(())
    }

    pub(crate) fn scalar_float_immediate(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let immediate = (op >> 13) & 255;
        let sign = immediate >> 7;
        let exponent = ((immediate >> 4) & 7) ^ 4;
        let fraction = immediate & 15;
        let value = if op & (1 << 22) == 0 {
            RawFloat::Single((sign << 31) | ((exponent + 124) << 23) | (fraction << 19))
        } else {
            RawFloat::Double(
                (u64::from(sign) << 63) | ((u64::from(exponent) + 1020) << 52) | (u64::from(fraction) << 48),
            )
        };
        self.cpu.vectors[(op & 31) as usize] = u128::from(value.bits());
        Ok(())
    }

    pub(crate) fn scalar_float_unary(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let bits = 32 << ((op >> 22) & 1);
        let sign = 1u128 << (bits - 1);
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let value = match op & 0x0001_8000 {
            0 => input,
            0x8000 => input & !sign,
            0x1_0000 => input ^ sign,
            _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
        };
        self.cpu.vectors[(op & 31) as usize] = value & ((1u128 << bits) - 1);
        Ok(())
    }

    pub(crate) fn count_vector_bits(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let mut bytes = self.cpu.vectors[((op >> 5) & 31) as usize].to_le_bytes();
        let width = if op & (1 << 30) == 0 { 8 } else { 16 };
        for byte in &mut bytes[..width] {
            *byte = byte.count_ones() as u8;
        }
        bytes[width..].fill(0);
        self.cpu.vectors[(op & 31) as usize] = u128::from_le_bytes(bytes);
        Ok(())
    }

    pub(crate) fn accumulate_pairwise_long(&mut self, op: u32) -> Result<(), Fault> {
        let size = (op >> 22) & 3;
        if size == 3 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let source_bits = 8 << size;
        let dest_bits = source_bits * 2;
        let vector_bits = if op & (1 << 30) == 0 { 64 } else { 128 };
        let lanes = vector_bits / dest_bits;
        let signed = op & (1 << 29) == 0;
        let source = self.cpu.vectors[((op >> 5) & 31) as usize];
        let dest_index = (op & 31) as usize;
        let mut dest = self.cpu.vectors[dest_index];
        let source_mask = (1u128 << source_bits) - 1;
        let dest_mask = (1u128 << dest_bits) - 1;
        for lane in 0..lanes {
            let left = (source >> (lane * 2 * source_bits)) & source_mask;
            let right = (source >> ((lane * 2 + 1) * source_bits)) & source_mask;
            let shift = lane * dest_bits;
            let accumulated = (dest >> shift) & dest_mask;
            let value = extend_element(accumulated, dest_bits, signed)
                .wrapping_add(extend_element(left, source_bits, signed))
                .wrapping_add(extend_element(right, source_bits, signed)) as u128
                & dest_mask;
            dest = (dest & !(dest_mask << shift)) | (value << shift);
        }
        if vector_bits == 64 {
            dest &= u128::from(u64::MAX);
        }
        self.cpu.vectors[dest_index] = dest;
        Ok(())
    }

    pub(crate) fn invert_vector_bits(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let width = if op & (1 << 30) == 0 { 8 } else { 16 };
        let mask = if width == 16 { u128::MAX } else { u128::from(u64::MAX) };
        let source = self.cpu.vectors[((op >> 5) & 31) as usize];
        self.cpu.vectors[(op & 31) as usize] = !source & mask;
        Ok(())
    }

    pub(crate) fn vector_float_sign(&mut self, op: u32) -> Result<(), Fault> {
        let lane_bits = 32 << ((op >> 22) & 1);
        let width = 64 << ((op >> 30) & 1);
        if width == 64 && lane_bits == 64 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let mut signs = 0;
        for offset in (0..width).step_by(lane_bits as usize) {
            signs |= 1u128 << (offset + lane_bits - 1);
        }
        let value = if op & (1 << 29) != 0 {
            input ^ signs
        } else {
            input & !signs
        };
        self.cpu.vectors[(op & 31) as usize] = value & (u128::MAX >> (128 - width));
        Ok(())
    }

    pub(crate) fn integer_sign(&mut self, op: u32) -> Result<(), Fault> {
        let bits = 8 << ((op >> 22) & 3);
        let scalar = op & (1 << 28) != 0;
        let width = if scalar { 64 } else { 64 << ((op >> 30) & 1) };
        if (scalar && bits != 64) || (!scalar && bits == 64 && width == 64) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let mask = (1_u128 << bits) - 1;
        let sign = 1_u128 << (bits - 1);
        let negate = op & (1 << 29) != 0;
        let mut result = 0_u128;
        for offset in (0..width).step_by(bits as usize) {
            let lane = (input >> offset) & mask;
            let value = if negate || lane & sign != 0 {
                0_u128.wrapping_sub(lane) & mask
            } else {
                lane
            };
            result |= value << offset;
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn wide_arithmetic(&mut self, op: u32) -> Result<(), Fault> {
        let size = (op >> 22) & 3;
        if size == 3 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let bits = 8 << size;
        let mask = (1_u128 << bits) - 1;
        let wide_mask = (1_u128 << (bits * 2)) - 1;
        let lhs = self.cpu.vectors[((op >> 5) & 31) as usize];
        let rhs = self.cpu.vectors[((op >> 16) & 31) as usize] >> (((op >> 30) & 1) * 64);
        let mut result = 0_u128;
        for offset in (0..64).step_by(bits as usize) {
            let a = ((lhs >> (offset * 2)) & wide_mask) as i128;
            let narrow = (rhs >> offset) & mask;
            let b = if op & (1 << 29) == 0 {
                ((narrow << (128 - bits)) as i128) >> (128 - bits)
            } else {
                narrow as i128
            };
            let value = if op & 0x2000 == 0 { a + b } else { a - b };
            result |= ((value as u128) & wide_mask) << (offset * 2);
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn narrow_vector(&mut self, op: u32) -> Result<(), Fault> {
        let size = (op >> 22) & 3;
        if size == 3 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let bits = 8 << size;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let destination = (op & 31) as usize;
        let mask = (1u128 << bits) - 1;
        let mut narrowed = 0;
        for offset in (0..64).step_by(bits as usize) {
            narrowed |= ((input >> (offset * 2)) & mask) << offset;
        }
        self.write_narrowed_half(op, destination, narrowed);
        Ok(())
    }

    fn write_narrowed_half(&mut self, op: u32, destination: usize, narrowed: u128) {
        self.cpu.vectors[destination] = if op & (1 << 30) == 0 {
            narrowed
        } else {
            (self.cpu.vectors[destination] & u128::from(u64::MAX)) | (narrowed << 64)
        };
    }

    pub(crate) fn shrn_vector(&mut self, op: u32) -> Result<(), Fault> {
        let imm = (op >> 16) & 127;
        if !(8..64).contains(&imm) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let bits = 1 << imm.ilog2();
        let shift = 2 * bits - imm;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let destination = (op & 31) as usize;
        let mask = (1u128 << bits) - 1;
        let source_mask = (1u128 << (bits * 2)) - 1;
        let mut narrowed = 0;
        for offset in (0..64).step_by(bits as usize) {
            let lane = (input >> (offset * 2)) & source_mask;
            narrowed |= ((lane >> shift) & mask) << offset;
        }
        self.write_narrowed_half(op, destination, narrowed);
        Ok(())
    }

    pub(crate) fn widen_arithmetic(&mut self, op: u32) -> Result<(), Fault> {
        let size = (op >> 22) & 3;
        if size == 3 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let bits = 8 << size;
        let mask = (1u128 << bits) - 1;
        let output_mask = (1u128 << (bits * 2)) - 1;
        let source_offset = ((op >> 30) & 1) * 64;
        let lhs = self.cpu.vectors[((op >> 5) & 31) as usize] >> source_offset;
        let rhs = self.cpu.vectors[((op >> 16) & 31) as usize] >> source_offset;
        let accumulator = self.cpu.vectors[(op & 31) as usize];
        let extend = |value: u128| {
            if op & (1 << 29) == 0 {
                ((value << (128 - bits)) as i128) >> (128 - bits)
            } else {
                value as i128
            }
        };
        let mut result = 0;
        for offset in (0..64).step_by(bits as usize) {
            let a = extend((lhs >> offset) & mask);
            let b = extend((rhs >> offset) & mask);
            let previous = ((accumulator >> (offset * 2)) & output_mask) as i128;
            let value = match op & 0xfc00 {
                0x0000 => a + b,
                0x8000 => previous + a * b,
                0xa000 => previous - a * b,
                0xc000 => a * b,
                _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
            };
            result |= ((value as u128) & output_mask) << (offset * 2);
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn widen_shift(&mut self, op: u32) -> Result<(), Fault> {
        let imm = (op >> 16) & 127;
        if !(8..64).contains(&imm) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let bits = 1 << imm.ilog2();
        let shift = imm - bits;
        let source_offset = ((op >> 30) & 1) * 64;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize] >> source_offset;
        let mask = (1u128 << bits) - 1;
        let output_mask = (1u128 << (bits * 2)) - 1;
        let mut result = 0;
        for offset in (0..64).step_by(bits as usize) {
            let lane = (input >> offset) & mask;
            let extended = if op & (1 << 29) == 0 {
                (((lane << (128 - bits)) as i128) >> (128 - bits)) as u128
            } else {
                lane
            };
            result |= ((extended << shift) & output_mask) << (offset * 2);
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn shift_immediate(&mut self, op: u32) -> Result<(), Fault> {
        let imm = (op >> 16) & 127;
        let operation = (op >> 12) & 15;
        let unsigned = op & (1 << 29) != 0;
        let scalar = op & 0xff80_fc00 == 0x5f00_5400;
        let vector_bits = if scalar || op & (1 << 30) == 0 { 64 } else { 128 };
        if scalar {
            if imm < 64 || operation != 5 || unsigned {
                return Err(Fault::Instruction { pc: self.cpu.pc, op });
            }
        } else if imm < 8 || (imm >= 64 && vector_bits == 64) || (operation == 4 && !unsigned) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let bits = 1 << imm.ilog2();
        let mask = (1u128 << bits) - 1;
        let input = self.cpu.vectors[((op >> 5) & 31) as usize];
        let dst = (op & 31) as usize;
        let old = self.cpu.vectors[dst];
        let mut result = 0;
        for offset in (0..vector_bits).step_by(bits as usize) {
            let lane = (input >> offset) & mask;
            let previous = (old >> offset) & mask;
            let value = if operation == 5 {
                let shift = imm - bits;
                let keep = if unsigned { (1u128 << shift) - 1 } else { 0 };
                (lane << shift) | (previous & keep)
            } else {
                let shift = 2 * bits - imm;
                if operation == 4 {
                    (lane >> shift) | (previous & !(mask >> shift))
                } else {
                    let extended = if unsigned {
                        lane as i128
                    } else {
                        ((lane << (128 - bits)) as i128) >> (128 - bits)
                    };
                    let rounding = if operation & 2 != 0 { 1i128 << (shift - 1) } else { 0 };
                    let shifted = ((extended + rounding) >> shift) as u128;
                    shifted.wrapping_add(if operation & 1 != 0 { previous } else { 0 })
                }
            };
            result |= (value & mask) << offset;
        }
        self.cpu.vectors[dst] = result;
        Ok(())
    }

    pub(crate) fn table_lookup(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let first = ((op >> 5) & 31) as usize;
        let tables = (((op >> 13) & 3) + 1) as usize;
        let dst = (op & 31) as usize;
        let indexes = self.cpu.vectors[((op >> 16) & 31) as usize].to_le_bytes();
        let lanes = if op & (1 << 30) == 0 { 8 } else { 16 };
        let old = self.cpu.vectors[dst].to_le_bytes();
        let mut result = [0; 16];
        for (lane, raw) in indexes[..lanes].iter().enumerate() {
            let index = usize::from(*raw);
            if index < tables * 16 {
                let vector = self.cpu.vectors[(first + index / 16) % 32];
                result[lane] = (vector >> ((index % 16) * 8)) as u8;
            } else if op & (1 << 12) != 0 {
                result[lane] = old[lane];
            }
        }
        self.cpu.vectors[dst] = u128::from_le_bytes(result);
        Ok(())
    }

    pub(crate) fn multiple_vector_transfer(&mut self, op: u32) -> Result<(), Fault> {
        let invalid = || Fault::Instruction { pc: self.cpu.pc, op };
        let (registers, fields): (usize, usize) = match (op >> 12) & 15 {
            0 => (4, 4),
            2 => (4, 1),
            4 => (3, 3),
            6 => (3, 1),
            7 => (1, 1),
            8 => (2, 2),
            10 => (2, 1),
            _ => return Err(invalid()),
        };
        let register_bytes = if op & (1 << 30) == 0 { 8 } else { 16 };
        let bytes = 1usize << ((op >> 10) & 3);
        let lanes = register_bytes / bytes;
        let post = op & (1 << 23) != 0;
        let rm = ((op >> 16) & 31) as usize;
        if (!post && rm != 0) || (lanes == 1 && fields != 1) {
            return Err(invalid());
        }
        self.cpu.require_simd()?;
        let first = (op & 31) as usize;
        let rn = ((op >> 5) & 31) as usize;
        let base = self.cpu.memory_base(rn)?;
        let count = registers * lanes;
        let load = op & (1 << 22) != 0;
        for i in 0..count {
            let reg = if fields == 1 { i / lanes } else { i % fields };
            let lane = if fields == 1 { i % lanes } else { i / fields };
            let shift = lane * bytes * 8;
            let address = base.wrapping_add((i * bytes) as u64);
            if load {
                let value = self.read_data(DataAccess::read(address, bytes, self.cpu.mode, DataKind::Structure)?)?;
                let mask = ((1u128 << (bytes * 8)) - 1) << shift;
                let previous = self.cpu.vectors[(first + reg) % 32];
                let result = (previous & !mask) | (value << shift);
                self.cpu.vectors[(first + reg) % 32] = if register_bytes == 8 {
                    u128::from(result as u64)
                } else {
                    result
                };
            } else {
                let value = self.cpu.vectors[(first + reg) % 32] >> shift;
                self.write_data(
                    DataAccess::write(address, bytes, self.cpu.mode, DataKind::Structure)?,
                    value,
                )?;
            }
        }
        if post {
            let increment = if rm == 31 {
                (count * bytes) as u64
            } else {
                self.cpu.read(rm, false)
            };
            self.cpu.write(rn, true, base.wrapping_add(increment));
        }
        Ok(())
    }

    pub(crate) fn pairwise_add(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let dest = (op & 31) as usize;
        if op & 0xffff_fc00 == 0x5ef1_b800 {
            let source = self.cpu.vectors[((op >> 5) & 31) as usize];
            let sum = (source as u64).wrapping_add((source >> 64) as u64);
            self.cpu.vectors[dest] = u128::from(sum);
            return Ok(());
        }
        let size = (op >> 22) & 3;
        let vector_bits = if op & (1 << 30) == 0 { 64 } else { 128 };
        if size == 3 && vector_bits == 64 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        let lane_bits = 8 << size;
        let lanes = vector_bits / lane_bits;
        let mask = (1u128 << lane_bits) - 1;
        let left = self.cpu.vectors[((op >> 5) & 31) as usize];
        let right = self.cpu.vectors[((op >> 16) & 31) as usize];
        let mut result = 0;
        for lane in 0..lanes {
            let source = if lane < lanes / 2 { left } else { right };
            let index = if lane < lanes / 2 {
                lane * 2
            } else {
                (lane - lanes / 2) * 2
            };
            let first = (source >> (index * lane_bits)) & mask;
            let second = (source >> ((index + 1) * lane_bits)) & mask;
            result |= ((first + second) & mask) << (lane * lane_bits);
        }
        self.cpu.vectors[dest] = result;
        Ok(())
    }

    pub(crate) fn reduce_vector(&mut self, op: u32) -> Result<(), Fault> {
        let bits = 8 << ((op >> 22) & 3);
        let width = if op & (1 << 30) == 0 { 64 } else { 128 };
        if bits == 64 || (bits == 32 && width == 64) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let vector = self.cpu.vectors[((op >> 5) & 31) as usize];
        let mask = (1u128 << bits) - 1;
        let sign = if op & (1 << 29) == 0 { 1 << (bits - 1) } else { 0 };
        let mut acc = vector & mask;
        for offset in (bits..width).step_by(bits as usize) {
            let lane = (vector >> offset) & mask;
            if op & (1 << 12) != 0 {
                acc = (acc + lane) & mask;
            } else if op & (1 << 16) != 0 {
                acc = (acc ^ sign).min(lane ^ sign) ^ sign;
            } else {
                acc = (acc ^ sign).max(lane ^ sign) ^ sign;
            }
        }
        self.cpu.vectors[(op & 31) as usize] = acc;
        Ok(())
    }

    pub(crate) fn copy_lane(&mut self, op: u32) -> Result<(), Fault> {
        let imm5 = (op >> 16) & 31;
        let size = imm5.trailing_zeros();
        let invalid = || Fault::Instruction { pc: self.cpu.pc, op };
        if size > 3 {
            return Err(invalid());
        }
        let bits = 8 << size;
        let mask = (1u128 << bits) - 1;
        let offset = (imm5 >> (size + 1)) * bits;
        let src = ((op >> 5) & 31) as usize;
        let dst = (op & 31) as usize;
        let wide = op & (1 << 30) != 0;
        let operation = (op >> 11) & 15;
        let insert = op & (1 << 29) != 0 || operation == 3;
        let signed = operation == 5;
        if !insert && ((signed && size >= if wide { 3 } else { 2 }) || (!signed && wide != (size == 3))) {
            return Err(invalid());
        }
        self.cpu.require_simd()?;
        if insert {
            let value = if op & (1 << 29) != 0 {
                self.cpu.vectors[src] >> ((operation >> size) * bits)
            } else {
                u128::from(self.cpu.read(src, false))
            };
            self.cpu.vectors[dst] = (self.cpu.vectors[dst] & !(mask << offset)) | ((value & mask) << offset);
        } else {
            let lane = (self.cpu.vectors[src] >> offset) & mask;
            let value = if signed {
                (((lane << (128 - bits)) as i128) >> (128 - bits)) as u64
            } else {
                lane as u64
            };
            self.cpu
                .write(dst, false, if wide { value } else { value & u64::from(u32::MAX) });
        }
        Ok(())
    }

    pub(crate) fn single_vector_transfer(&mut self, op: u32) -> Result<(), Fault> {
        let invalid = || Fault::Instruction { pc: self.cpu.pc, op };
        let post = op & (1 << 23) != 0;
        let rm = ((op >> 16) & 31) as usize;
        if !post && rm != 0 {
            return Err(invalid());
        }
        let size = (op >> 10) & 3;
        let s = (op >> 12) & 1;
        let q = (op >> 30) & 1;
        let read = op & (1 << 22) != 0;
        let scale = (op >> 14) & 3;
        let registers = (((op >> 13) & 1) << 1 | ((op >> 21) & 1)) + 1;
        let bytes: u32 = match scale {
            0 => 1,
            1 if size & 1 == 0 => 2,
            2 if size == 0 => 4,
            2 if size == 1 && s == 0 => 8,
            3 if read && s == 0 => 1 << size,
            _ => return Err(invalid()),
        };
        self.cpu.require_simd()?;
        let index = ((q << 3) | (s << 2) | size) >> bytes.ilog2();
        let dst = (op & 31) as usize;
        let rn = ((op >> 5) & 31) as usize;
        let address = self.cpu.memory_base(rn)?;
        let width = 8 * bytes;
        let shift = width * index;
        for register in 0..registers {
            let current = (dst + register as usize) % 32;
            let element_address = address.wrapping_add(u64::from(register * bytes));
            if read {
                let value = u128::from(self.read_data(DataAccess::read(
                    element_address,
                    bytes as usize,
                    self.cpu.mode,
                    DataKind::Structure,
                )?)? as u64);
                if scale == 3 {
                    let mut result = 0;
                    for shift in (0..(64 << q)).step_by(width as usize) {
                        result |= value << shift;
                    }
                    self.cpu.vectors[current] = result;
                } else {
                    let mask = ((1u128 << width) - 1) << shift;
                    self.cpu.vectors[current] = (self.cpu.vectors[current] & !mask) | (value << shift);
                }
            } else {
                self.write_data(
                    DataAccess::write(element_address, bytes as usize, self.cpu.mode, DataKind::Structure)?,
                    self.cpu.vectors[current] >> shift,
                )?;
            }
        }
        if post {
            let increment = if rm == 31 {
                u64::from(bytes * registers)
            } else {
                self.cpu.read(rm, false)
            };
            self.cpu.write(rn, true, address.wrapping_add(increment));
        }
        Ok(())
    }

    pub(crate) fn extract_vector(&mut self, op: u32) -> Result<(), Fault> {
        let width = if op & (1 << 30) == 0 { 64 } else { 128 };
        let shift = ((op >> 11) & 15) * 8;
        if shift >= width {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let mask = u128::MAX >> (128 - width);
        let low = self.cpu.vectors[((op >> 5) & 31) as usize] & mask;
        let high = self.cpu.vectors[((op >> 16) & 31) as usize];
        let value = (low >> shift) | high.checked_shl(width - shift).unwrap_or(0);
        self.cpu.vectors[(op & 31) as usize] = value & mask;
        Ok(())
    }

    pub(crate) fn vector_integer(&mut self, op: u32) -> Result<(), Fault> {
        let lane_bits = 8 << ((op >> 22) & 3);
        let width = if op & (1 << 30) == 0 { 64 } else { 128 };
        if lane_bits == 64 && (width == 64 || matches!(op & 0xfc00, 0x6400 | 0x6c00 | 0x9400 | 0x9c00)) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let lhs = self.cpu.vectors[((op >> 5) & 31) as usize];
        let rhs = self.cpu.vectors[((op >> 16) & 31) as usize];
        let accumulator = self.cpu.vectors[(op & 31) as usize];
        let mask = (1u128 << lane_bits) - 1;
        let unsigned = op & (1 << 29) != 0;
        let sign = if unsigned { 0 } else { 1u128 << (lane_bits - 1) };
        let mut result = 0;
        for offset in (0..width).step_by(lane_bits as usize) {
            let a = (lhs >> offset) & mask;
            let b = (rhs >> offset) & mask;
            let negative = a & (1 << (lane_bits - 1)) != 0;
            let all_if = |yes: bool| if yes { mask } else { 0 };
            let value = match op & 0xfc00 {
                0x3400 => all_if((a ^ sign) > (b ^ sign)),
                0x3c00 => all_if((a ^ sign) >= (b ^ sign)),
                0x6400 => (a ^ sign).max(b ^ sign) ^ sign,
                0x6c00 => (a ^ sign).min(b ^ sign) ^ sign,
                0x9c00 => a * b,
                0x9400 if unsigned => ((accumulator >> offset) & mask).wrapping_sub(a * b),
                0x9400 => ((accumulator >> offset) & mask) + a * b,
                0x8400 if unsigned => a.wrapping_sub(b),
                0x8400 => a + b,
                0x8c00 if unsigned => all_if(a == b),
                0x8c00 => all_if(a & b != 0),
                0x8800 if unsigned => all_if(!negative),
                0x8800 => all_if(!negative && a != 0),
                0x9800 if unsigned => all_if(negative || a == 0),
                0x9800 => all_if(a == 0),
                0xa800 => all_if(negative),
                _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
            };
            result |= (value & mask) << offset;
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn vector_logic(&mut self, op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let dst = (op & 31) as usize;
        let a = self.cpu.vectors[((op >> 5) & 31) as usize];
        let b = self.cpu.vectors[((op >> 16) & 31) as usize];
        let d = self.cpu.vectors[dst];
        let value = match (((op >> 29) & 1) << 2) | ((op >> 22) & 3) {
            0 => a & b,
            1 => a & !b,
            2 => a | b,
            3 => a | !b,
            4 => a ^ b,
            5 => (d & a) | (!d & b),
            6 => (b & a) | (!b & d),
            _ => (!b & a) | (b & d),
        };
        self.cpu.vectors[dst] = if op & (1 << 30) == 0 {
            value & u128::from(u64::MAX)
        } else {
            value
        };
        Ok(())
    }

    pub(crate) fn permute_vector(&mut self, op: u32) -> Result<(), Fault> {
        let lane_bits = 8 << ((op >> 22) & 3);
        let width = if op & (1 << 30) == 0 { 64 } else { 128 };
        let lanes = width / lane_bits;
        if lanes < 2 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let sources = [
            self.cpu.vectors[((op >> 5) & 31) as usize],
            self.cpu.vectors[((op >> 16) & 31) as usize],
        ];
        let part = (op >> 14) & 1;
        let mask = (1u128 << lane_bits) - 1;
        let mut result = 0;
        for lane in 0..lanes {
            let (source, index) = match (op >> 12) & 3 {
                1 => (lane / (lanes / 2), (2 * lane + part) % lanes), // UZP
                2 => (lane % 2, (lane & !1) + part),                  // TRN
                3 => (lane % 2, lane / 2 + part * (lanes / 2)),       // ZIP
                _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
            };
            let value = (sources[source as usize] >> (lane_bits * index)) & mask;
            result |= value << (lane_bits * lane);
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn rev64_vector(&mut self, _op: u32) -> Result<(), Fault> {
        let lane_bits = 8 << ((_op >> 22) & 3);
        let container_bits = if _op & (1 << 29) == 0 { 64 } else { 32 };
        if lane_bits >= container_bits {
            return Err(Fault::Instruction {
                pc: self.cpu.pc,
                op: _op,
            });
        }
        self.cpu.require_simd()?;
        let vector_bits = if _op & (1 << 30) == 0 { 64 } else { 128 };
        let lanes_per_container = container_bits / lane_bits;
        let mask = (1u128 << lane_bits) - 1;
        let source = self.cpu.vectors[((_op >> 5) & 31) as usize];
        let mut result = 0;
        for container in (0..vector_bits).step_by(container_bits) {
            for lane in 0..lanes_per_container {
                let source_offset = container + (lanes_per_container - 1 - lane) * lane_bits;
                let value = (source >> source_offset) & mask;
                result |= value << (container + lane * lane_bits);
            }
        }
        self.cpu.vectors[(_op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn dot_product_vector(&mut self, _op: u32) -> Result<(), Fault> {
        self.cpu.require_simd()?;
        let signed = _op & (1 << 29) == 0;
        let vector_bits = if _op & (1 << 30) == 0 { 64 } else { 128 };
        let source_n = self.cpu.vectors[((_op >> 5) & 31) as usize];
        let source_m = self.cpu.vectors[((_op >> 16) & 31) as usize];
        let destination = self.cpu.vectors[(_op & 31) as usize];
        let mut result = 0;

        for lane in 0..vector_bits / 32 {
            let lane_shift = lane * 32;
            let mut accumulator = (destination >> lane_shift) as u32;
            for byte in 0..4 {
                let shift = lane_shift + byte * 8;
                let a = (source_n >> shift) as u8;
                let b = (source_m >> shift) as u8;
                if signed {
                    let product = i32::from(a as i8).wrapping_mul(i32::from(b as i8));
                    accumulator = accumulator.wrapping_add(product as u32);
                } else {
                    accumulator = accumulator.wrapping_add(u32::from(a) * u32::from(b));
                }
            }
            result |= u128::from(accumulator) << lane_shift;
        }

        self.cpu.vectors[(_op & 31) as usize] = result;
        Ok(())
    }

    pub(crate) fn shift_vector(&mut self, op: u32) -> Result<(), Fault> {
        let lane_bits = 8 << ((op >> 22) & 3);
        let vector_bits = if op & (1 << 30) == 0 { 64 } else { 128 };
        if vector_bits == 64 && lane_bits == 64 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;
        let mask = (1u128 << lane_bits) - 1;
        let data = self.cpu.vectors[((op >> 5) & 31) as usize];
        let shifts = self.cpu.vectors[((op >> 16) & 31) as usize];
        let unsigned = op & (1 << 29) != 0;
        let mut result = 0;
        for offset in (0..vector_bits).step_by(lane_bits as usize) {
            let value = (data >> offset) & mask;
            let shift = (shifts >> offset) as i8;
            let amount = u32::from(shift.unsigned_abs());
            let shifted = if shift >= 0 {
                value.checked_shl(amount).unwrap_or(0)
            } else if unsigned {
                value.checked_shr(amount).unwrap_or(0)
            } else {
                let signed = ((value << (128 - lane_bits)) as i128) >> (128 - lane_bits);
                (signed >> amount.min(lane_bits - 1)) as u128
            };
            result |= (shifted & mask) << offset;
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }
}
