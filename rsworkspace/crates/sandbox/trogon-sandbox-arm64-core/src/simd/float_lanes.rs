use crate::{
    Fault, Machine,
    float::{Arithmetic, Control, RawFloat, RawInteger},
};

pub(crate) enum FloatLanes {
    ConvertInteger,
    Multiply,
    AbsoluteDifference,
}

impl Machine {
    pub(crate) fn simd_float_lanes(&mut self, op: u32, operation: FloatLanes) -> Result<(), Fault> {
        let double = op & (1 << 22) != 0;
        let scalar = op & (1 << 28) != 0;
        let wide = op & (1 << 30) != 0;
        if double && !wide {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        self.cpu.require_simd()?;

        let bits = if double { 64 } else { 32 };
        let width = if scalar {
            bits
        } else if wide {
            128
        } else {
            64
        };
        let left = self.cpu.vectors[((op >> 5) & 31) as usize];
        let right = self.cpu.vectors[((op >> 16) & 31) as usize];
        let float = |raw: u128| {
            if double {
                RawFloat::Double(raw as u64)
            } else {
                RawFloat::Single(raw as u32)
            }
        };
        let mut result = 0;
        for shift in (0..width).step_by(bits) {
            let control = Control::from_fpcr(self.cpu.fpcr);
            let lhs = left >> shift;
            let lane = match operation {
                FloatLanes::ConvertInteger => {
                    let integer = match (double, op & (1 << 29) != 0) {
                        (false, false) => RawInteger::Signed32(lhs as i32),
                        (false, true) => RawInteger::Unsigned32(lhs as u32),
                        (true, false) => RawInteger::Signed64(lhs as i64),
                        (true, true) => RawInteger::Unsigned64(lhs as u64),
                    };
                    float(0).convert_integer(integer, control)
                }
                FloatLanes::Multiply => float(lhs).arithmetic(float(right >> shift), Arithmetic::Multiply, control),
                FloatLanes::AbsoluteDifference => {
                    float(lhs).arithmetic(float(right >> shift), Arithmetic::Subtract, control)
                }
            };
            self.cpu.fpsr |= lane.exceptions.bits();
            let mut value = lane.value.bits();
            if matches!(operation, FloatLanes::AbsoluteDifference) {
                // FABD takes the magnitude after rounding the subtraction.
                value &= !(1_u64 << (bits - 1));
            }
            result |= u128::from(value) << shift;
        }
        self.cpu.vectors[(op & 31) as usize] = result;
        Ok(())
    }
}
