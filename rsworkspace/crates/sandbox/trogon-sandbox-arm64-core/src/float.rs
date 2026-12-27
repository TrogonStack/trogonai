#[derive(Clone, Copy)]
pub(crate) enum RawFloat {
    Single(u32),
    Double(u64),
}

#[derive(Clone, Copy)]
enum Rounding {
    NearestEven,
    Positive,
    Negative,
    Zero,
}

pub(crate) struct Control {
    rounding: Rounding,
    flush_input: bool,
    default_nan: bool,
}

impl Control {
    pub(crate) fn from_fpcr(fpcr: u64) -> Self {
        Self {
            rounding: match (fpcr >> 22) & 3 {
                0 => Rounding::NearestEven,
                1 => Rounding::Positive,
                2 => Rounding::Negative,
                _ => Rounding::Zero,
            },
            flush_input: fpcr & (1 << 24) != 0,
            default_nan: fpcr & (1 << 25) != 0,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Exceptions(u64);

impl Exceptions {
    const INVALID: Self = Self(1);
    const DIVIDE_BY_ZERO: Self = Self(1 << 1);
    const OVERFLOW: Self = Self(1 << 2);
    const UNDERFLOW: Self = Self(1 << 3);
    const INEXACT: Self = Self(1 << 4);
    const INPUT_DENORMAL: Self = Self(1 << 7);

    pub(crate) fn bits(self) -> u64 {
        self.0
    }
}

pub(crate) struct Outcome {
    pub(crate) value: RawFloat,
    pub(crate) exceptions: Exceptions,
}

impl RawFloat {
    pub(crate) fn from_immediate(immediate: u8, double: bool) -> Self {
        let sign = immediate >> 7;
        let exponent = ((immediate >> 4) & 7) ^ 4;
        let fraction = immediate & 15;
        if double {
            Self::Double((u64::from(sign) << 63) | ((u64::from(exponent) + 1020) << 52) | (u64::from(fraction) << 48))
        } else {
            Self::Single((u32::from(sign) << 31) | ((u32::from(exponent) + 124) << 23) | (u32::from(fraction) << 19))
        }
    }

    pub(crate) fn bits(self) -> u64 {
        match self {
            Self::Single(bits) => u64::from(bits),
            Self::Double(bits) => bits,
        }
    }

    fn fraction_bits(self) -> u32 {
        match self {
            Self::Single(_) => 23,
            Self::Double(_) => 52,
        }
    }

    fn exponent_bits(self) -> u32 {
        match self {
            Self::Single(_) => 8,
            Self::Double(_) => 11,
        }
    }

    fn outcome(self, bits: u64, exceptions: Exceptions) -> Outcome {
        Outcome {
            value: match self {
                Self::Single(_) => Self::Single(bits as u32),
                Self::Double(_) => Self::Double(bits),
            },
            exceptions,
        }
    }

    pub(crate) fn sqrt(self, control: Control) -> Outcome {
        let bits = self.bits();
        let fraction_bits = self.fraction_bits();
        let precision = fraction_bits + 1;
        let exponent_mask = (1_u64 << self.exponent_bits()) - 1;
        let bias = (exponent_mask >> 1) as i32;
        let sign = 1_u64 << (fraction_bits + self.exponent_bits());
        let hidden = 1_u64 << fraction_bits;
        let fraction = bits & (hidden - 1);
        let field = (bits >> fraction_bits) & exponent_mask;
        let default_nan = (exponent_mask << fraction_bits) | (hidden >> 1);
        if field == exponent_mask {
            if fraction != 0 {
                let exceptions = if fraction & (hidden >> 1) == 0 {
                    Exceptions::INVALID
                } else {
                    Exceptions::default()
                };
                let result = if control.default_nan {
                    default_nan
                } else {
                    bits | (hidden >> 1)
                };
                return self.outcome(result, exceptions);
            }
            if bits & sign == 0 {
                return self.outcome(bits, Exceptions::default());
            }
            return self.outcome(default_nan, Exceptions::INVALID);
        }
        if field == 0 {
            if fraction == 0 {
                return self.outcome(bits, Exceptions::default());
            }
            if control.flush_input {
                return self.outcome(bits & sign, Exceptions::INPUT_DENORMAL);
            }
        }
        if bits & sign != 0 {
            return self.outcome(default_nan, Exceptions::INVALID);
        }
        let significand = fraction | if field == 0 { 0 } else { hidden };
        let exponent = if field == 0 { 1 - bias } else { field as i32 - bias } - fraction_bits as i32;
        let leading = (63 - significand.leading_zeros()) as i32;
        let mut root_exponent = (leading + exponent).div_euclid(2);
        let unit_exponent = root_exponent - fraction_bits as i32;
        // This normalization yields exactly 2p-1 or 2p radicand bits, at most 106.
        let radicand = u128::from(significand) << (exponent - 2 * unit_exponent) as u32;
        let mut root = 0_u128;
        let mut remainder = 0_u128;
        for index in (0..precision).rev() {
            remainder = (remainder << 2) | ((radicand >> (2 * index)) & 3);
            let trial = (root << 2) | 1;
            root <<= 1;
            if remainder >= trial {
                remainder -= trial;
                root |= 1;
            }
        }
        let inexact = remainder != 0;
        let increment = match control.rounding {
            // A halfway root would require 4R = (2root+1)^2, impossible modulo 4.
            Rounding::NearestEven => remainder > root,
            Rounding::Positive => inexact,
            Rounding::Negative | Rounding::Zero => false,
        };
        root += u128::from(increment);
        if root == 1_u128 << precision {
            root >>= 1;
            root_exponent += 1;
        }
        let result = ((root_exponent + bias) as u64) << fraction_bits | (root as u64 - hidden);
        self.outcome(
            result,
            if inexact {
                Exceptions::INEXACT
            } else {
                Exceptions::default()
            },
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Finite,
    Infinity,
    QuietNaN,
    SignalingNaN,
}

struct Operand {
    bits: u64,
    negative: bool,
    class: Class,
    significand: u64,
    exponent: i32,
}

// A binary64 add aligns at most 53 bits across a 2045-bit exponent gap.
// 34 limbs also retain the carry, so cancellation never discards information.
struct Magnitude([u64; 34]);

impl Magnitude {
    fn shifted(value: u128, shift: u32) -> Self {
        let mut result = Self([0; 34]);
        for bit in 0..128 {
            if value & (1_u128 << bit) != 0 {
                let position = shift + bit;
                result.0[position as usize / 64] |= 1_u64 << (position % 64);
            }
        }
        result
    }

    fn width(&self) -> u32 {
        self.0
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, limb)| (*limb != 0).then(|| index as u32 * 64 + 64 - limb.leading_zeros()))
            .unwrap_or(0)
    }

    fn compare(&self, other: &Self) -> core::cmp::Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }

    fn add(mut self, other: &Self) -> Self {
        let mut carry = false;
        for (left, right) in self.0.iter_mut().zip(other.0) {
            let (sum, first) = left.overflowing_add(right);
            let (sum, second) = sum.overflowing_add(u64::from(carry));
            *left = sum;
            carry = first || second;
        }
        self
    }

    fn subtract(mut self, other: &Self) -> Self {
        let mut borrow = false;
        for (left, right) in self.0.iter_mut().zip(other.0) {
            let (difference, first) = left.overflowing_sub(right);
            let (difference, second) = difference.overflowing_sub(u64::from(borrow));
            *left = difference;
            borrow = first || second;
        }
        self
    }

    fn bit(&self, index: i32) -> bool {
        index >= 0 && (index as usize) < self.0.len() * 64 && self.0[index as usize / 64] & (1_u64 << (index % 64)) != 0
    }

    fn any_below(&self, end: i32) -> bool {
        (0..end.min(self.width() as i32)).any(|bit| self.bit(bit))
    }

    fn window(&self, start: i32, count: u32) -> u64 {
        let mut result = 0;
        for bit in 0..count {
            if self.bit(start + bit as i32) {
                result |= 1_u64 << bit;
            }
        }
        result
    }
}

impl RawFloat {
    fn unpack(self, control: &Control, exceptions: &mut Exceptions) -> Operand {
        let bits = self.bits();
        let fraction_bits = self.fraction_bits();
        let hidden = 1_u64 << fraction_bits;
        let mask = (1_u64 << self.exponent_bits()) - 1;
        let field = (bits >> fraction_bits) & mask;
        let fraction = bits & (hidden - 1);
        let class = if field != mask {
            Class::Finite
        } else if fraction == 0 {
            Class::Infinity
        } else if fraction & (hidden >> 1) != 0 {
            Class::QuietNaN
        } else {
            Class::SignalingNaN
        };
        let mut significand = fraction | if field != 0 { hidden } else { 0 };
        if field == 0 && fraction != 0 && control.flush_input {
            significand = 0;
            exceptions.0 |= Exceptions::INPUT_DENORMAL.0;
        }
        Operand {
            bits,
            negative: bits & (hidden << self.exponent_bits()) != 0,
            class,
            significand,
            exponent: field.max(1) as i32 - (mask >> 1) as i32 - fraction_bits as i32,
        }
    }

    pub(crate) fn arithmetic(self, right: Self, operation: Arithmetic, control: Control) -> Outcome {
        let mut exceptions = Exceptions::default();
        let left = self.unpack(&control, &mut exceptions);
        let right = right.unpack(&control, &mut exceptions);
        let fraction_bits = self.fraction_bits();
        let hidden = 1_u64 << fraction_bits;
        let infinity = ((1_u64 << self.exponent_bits()) - 1) << fraction_bits;
        let default_nan = infinity | (hidden >> 1);
        let signed = |bits, negative| bits | if negative { hidden << self.exponent_bits() } else { 0 };
        for class in [Class::SignalingNaN, Class::QuietNaN] {
            for operand in [&left, &right] {
                if operand.class == class {
                    if class == Class::SignalingNaN {
                        exceptions.0 |= Exceptions::INVALID.0;
                    }
                    return self.outcome(
                        if control.default_nan {
                            default_nan
                        } else {
                            operand.bits | (hidden >> 1)
                        },
                        exceptions,
                    );
                }
            }
        }
        let product_sign = left.negative ^ right.negative;
        let right_sign = right.negative ^ matches!(operation, Arithmetic::Subtract);
        let left_infinite = left.class == Class::Infinity;
        let right_infinite = right.class == Class::Infinity;
        let left_zero = left.class == Class::Finite && left.significand == 0;
        let right_zero = right.class == Class::Finite && right.significand == 0;
        let invalid = match operation {
            Arithmetic::Add | Arithmetic::Subtract => left_infinite && right_infinite && left.negative != right_sign,
            Arithmetic::Multiply => (left_infinite && right_zero) || (left_zero && right_infinite),
            Arithmetic::Divide => (left_infinite && right_infinite) || (left_zero && right_zero),
        };
        if invalid {
            exceptions.0 |= Exceptions::INVALID.0;
            return self.outcome(default_nan, exceptions);
        }
        if left_infinite || right_infinite {
            let (bits, negative) = match operation {
                Arithmetic::Add | Arithmetic::Subtract => {
                    (infinity, if left_infinite { left.negative } else { right_sign })
                }
                Arithmetic::Multiply => (infinity, product_sign),
                Arithmetic::Divide => (if left_infinite { infinity } else { 0 }, product_sign),
            };
            return self.outcome(signed(bits, negative), exceptions);
        }
        if matches!(operation, Arithmetic::Divide) && right_zero {
            exceptions.0 |= Exceptions::DIVIDE_BY_ZERO.0;
            return self.outcome(signed(infinity, product_sign), exceptions);
        }
        let (magnitude, exponent, negative) = match operation {
            Arithmetic::Add | Arithmetic::Subtract => {
                let exponent = left.exponent.min(right.exponent);
                let a = Magnitude::shifted(u128::from(left.significand), (left.exponent - exponent) as u32);
                let b = Magnitude::shifted(u128::from(right.significand), (right.exponent - exponent) as u32);
                if left.negative == right_sign {
                    (a.add(&b), exponent, left.negative)
                } else if a.compare(&b).is_lt() {
                    (b.subtract(&a), exponent, right_sign)
                } else {
                    (a.subtract(&b), exponent, left.negative)
                }
            }
            Arithmetic::Multiply => (
                Magnitude::shifted(u128::from(left.significand) * u128::from(right.significand), 0),
                left.exponent + right.exponent,
                product_sign,
            ),
            Arithmetic::Divide => {
                if left_zero {
                    return self.outcome(signed(0, product_sign), exceptions);
                }
                let a_width = 64 - left.significand.leading_zeros();
                let b_width = 64 - right.significand.leading_zeros();
                // The numerator has at most 2p+3 bits (109 for binary64).
                // Retain p+3 quotient bits and jam the exact remainder below them.
                let shift = fraction_bits + 4 + b_width - a_width;
                let numerator = u128::from(left.significand) << shift;
                let denominator = u128::from(right.significand);
                let quotient = (numerator / denominator) | u128::from(!numerator.is_multiple_of(denominator));
                (
                    Magnitude::shifted(quotient, 0),
                    left.exponent - right.exponent - shift as i32,
                    product_sign,
                )
            }
        };
        if magnitude.width() == 0 {
            let negative = match operation {
                Arithmetic::Multiply | Arithmetic::Divide => product_sign,
                Arithmetic::Add | Arithmetic::Subtract if left_zero && right_zero && left.negative == right_sign => {
                    left.negative
                }
                _ => matches!(control.rounding, Rounding::Negative),
            };
            return self.outcome(signed(0, negative), exceptions);
        }
        self.round_arithmetic(magnitude, exponent, negative, control, exceptions)
    }

    pub(crate) fn fused_multiply_add(
        self,
        multiplier: Self,
        addend: Self,
        negate_product: bool,
        negate_addend: bool,
        control: Control,
    ) -> Outcome {
        let mut exceptions = Exceptions::default();
        let left = self.unpack(&control, &mut exceptions);
        let right = multiplier.unpack(&control, &mut exceptions);
        let addend = addend.unpack(&control, &mut exceptions);
        let fraction_bits = self.fraction_bits();
        let hidden = 1_u64 << fraction_bits;
        let infinity = ((1_u64 << self.exponent_bits()) - 1) << fraction_bits;
        let default_nan = infinity | (hidden >> 1);
        let signed = |bits, negative| bits | if negative { hidden << self.exponent_bits() } else { 0 };
        let left_infinite = left.class == Class::Infinity;
        let right_infinite = right.class == Class::Infinity;
        let left_zero = left.class == Class::Finite && left.significand == 0;
        let right_zero = right.class == Class::Finite && right.significand == 0;
        let factor_nan = matches!(left.class, Class::QuietNaN | Class::SignalingNaN)
            || matches!(right.class, Class::QuietNaN | Class::SignalingNaN);
        // Darwin ARM64 raises invalid and returns the default NaN when a zero
        // times infinity meets a quiet addend. A signaling addend still wins.
        if !factor_nan
            && addend.class == Class::QuietNaN
            && ((left_infinite && right_zero) || (left_zero && right_infinite))
        {
            exceptions.0 |= Exceptions::INVALID.0;
            return self.outcome(default_nan, exceptions);
        }
        // Hardware fused multiply-add prefers a signaling NaN, then a quiet NaN,
        // and within each class takes the addend, then the first factor, then the second.
        for class in [Class::SignalingNaN, Class::QuietNaN] {
            for (operand, negate) in [(&addend, negate_addend), (&left, negate_product), (&right, false)] {
                if operand.class == class {
                    if class == Class::SignalingNaN {
                        exceptions.0 |= Exceptions::INVALID.0;
                    }
                    return self.outcome(
                        if control.default_nan {
                            default_nan
                        } else {
                            (operand.bits ^ signed(0, negate)) | (hidden >> 1)
                        },
                        exceptions,
                    );
                }
            }
        }
        let product_sign = left.negative ^ right.negative ^ negate_product;
        let addend_sign = addend.negative ^ negate_addend;
        let addend_infinite = addend.class == Class::Infinity;
        let addend_zero = addend.class == Class::Finite && addend.significand == 0;
        if (left_infinite && right_zero) || (left_zero && right_infinite) {
            exceptions.0 |= Exceptions::INVALID.0;
            return self.outcome(default_nan, exceptions);
        }
        let product_infinite = left_infinite || right_infinite;
        if product_infinite && addend_infinite && product_sign != addend_sign {
            exceptions.0 |= Exceptions::INVALID.0;
            return self.outcome(default_nan, exceptions);
        }
        if product_infinite || addend_infinite {
            let negative = if product_infinite { product_sign } else { addend_sign };
            return self.outcome(signed(infinity, negative), exceptions);
        }
        if (left_zero || right_zero) && addend_zero {
            let negative = if product_sign == addend_sign {
                product_sign
            } else {
                matches!(control.rounding, Rounding::Negative)
            };
            return self.outcome(signed(0, negative), exceptions);
        }
        if left_zero || right_zero {
            return self.round_arithmetic(
                Magnitude::shifted(u128::from(addend.significand), 0),
                addend.exponent,
                addend_sign,
                control,
                exceptions,
            );
        }
        let product_exponent = left.exponent + right.exponent;
        let exponent = product_exponent.min(addend.exponent);
        let shift_product = (product_exponent - exponent) as u32;
        let shift_addend = (addend.exponent - exponent) as u32;
        let product = u128::from(left.significand) * u128::from(right.significand);
        let product_bits = 2 * (fraction_bits + 1);
        let addend_bits = fraction_bits + 1;
        // Magnitude holds 34 limbs. A binary64 product can sit more than that
        // many bits above a tiny addend, and the reverse gap is just as large.
        if shift_product + product_bits > 34 * 64 || shift_addend + addend_bits > 34 * 64 {
            let (significand, dominant_exponent, dominant_sign, sticky) = if product_exponent > addend.exponent {
                (product, product_exponent, product_sign, addend.significand != 0)
            } else {
                (
                    u128::from(addend.significand),
                    addend.exponent,
                    addend_sign,
                    product != 0,
                )
            };
            let (magnitude, exponent) = if sticky {
                // Shift by two so the jammed bit sits below the guard bit. A
                // one-bit shift would make a far addend look like a halfway case
                // and could round a finite maximum all the way to infinity.
                let mut magnitude = Magnitude::shifted(significand, 2);
                let jam = Magnitude::shifted(1, 0);
                magnitude = if product_sign == addend_sign {
                    magnitude.add(&jam)
                } else {
                    magnitude.subtract(&jam)
                };
                (magnitude, dominant_exponent - 2)
            } else {
                (Magnitude::shifted(significand, 0), dominant_exponent)
            };
            return self.round_arithmetic(magnitude, exponent, dominant_sign, control, exceptions);
        }
        let placed_product = Magnitude::shifted(product, shift_product);
        let placed_addend = Magnitude::shifted(u128::from(addend.significand), shift_addend);
        let (magnitude, negative) = if product_sign == addend_sign {
            (placed_product.add(&placed_addend), product_sign)
        } else if placed_product.compare(&placed_addend).is_lt() {
            (placed_addend.subtract(&placed_product), addend_sign)
        } else if placed_addend.compare(&placed_product).is_lt() {
            (placed_product.subtract(&placed_addend), product_sign)
        } else {
            (Magnitude::shifted(0, 0), matches!(control.rounding, Rounding::Negative))
        };
        if magnitude.width() == 0 {
            let negative = if product_sign == addend_sign {
                product_sign
            } else {
                matches!(control.rounding, Rounding::Negative)
            };
            return self.outcome(signed(0, negative), exceptions);
        }
        self.round_arithmetic(magnitude, exponent, negative, control, exceptions)
    }

    pub(crate) fn convert_to_integer(self, signed: bool, wide: bool, control: Control) -> (u64, Exceptions) {
        let mut exceptions = Exceptions::default();
        let operand = self.unpack(&control, &mut exceptions);
        let limit = if wide { 64 } else { 32 };
        let saturate = |negative: bool| {
            if signed {
                if negative {
                    if wide {
                        i64::MIN as u64
                    } else {
                        u64::from(i32::MIN as u32)
                    }
                } else if wide {
                    i64::MAX as u64
                } else {
                    u64::from(i32::MAX as u32)
                }
            } else if negative {
                0
            } else if wide {
                u64::MAX
            } else {
                u64::from(u32::MAX)
            }
        };
        if matches!(operand.class, Class::QuietNaN | Class::SignalingNaN) {
            exceptions.0 |= Exceptions::INVALID.0;
            return (0, exceptions);
        }
        if operand.class == Class::Infinity {
            exceptions.0 |= Exceptions::INVALID.0;
            return (saturate(operand.negative), exceptions);
        }
        if operand.significand == 0 {
            return (0, exceptions);
        }
        let (magnitude, inexact) = if operand.exponent >= 0 {
            let shift = operand.exponent as u32;
            if shift >= 64 || operand.significand > u64::MAX >> shift {
                (u128::from(u64::MAX) + 1, false)
            } else {
                (u128::from(operand.significand << shift), false)
            }
        } else {
            let shift = (-operand.exponent) as u32;
            if shift >= 64 {
                (0, true)
            } else {
                (
                    u128::from(operand.significand >> shift),
                    operand.significand & ((1_u64 << shift) - 1) != 0,
                )
            }
        };
        let overflow = if signed {
            if operand.negative {
                magnitude > 1_u128 << (limit - 1)
            } else {
                magnitude > (1_u128 << (limit - 1)) - 1
            }
        } else {
            magnitude > (1_u128 << limit) - 1 || (operand.negative && magnitude != 0)
        };
        if overflow {
            exceptions.0 = Exceptions::INVALID.0 | (exceptions.0 & Exceptions::INPUT_DENORMAL.0);
            return (saturate(operand.negative), exceptions);
        }
        if inexact {
            exceptions.0 |= Exceptions::INEXACT.0;
        }
        let mut result = magnitude as u64;
        if operand.negative {
            result = result.wrapping_neg();
        }
        if !wide {
            result &= u64::from(u32::MAX);
        }
        (result, exceptions)
    }

    fn round_arithmetic(
        self,
        magnitude: Magnitude,
        exponent: i32,
        negative: bool,
        control: Control,
        mut exceptions: Exceptions,
    ) -> Outcome {
        let fraction_bits = self.fraction_bits();
        let hidden = 1_u64 << fraction_bits;
        let bias = ((1_u64 << self.exponent_bits()) - 1) as i32 / 2;
        let minimum = 1 - bias;
        let sign = if negative { hidden << self.exponent_bits() } else { 0 };
        let top = magnitude.width() as i32 - 1 + exponent;
        let tiny = top < minimum;
        if tiny && control.flush_input {
            exceptions.0 |= Exceptions::UNDERFLOW.0;
            return self.outcome(sign, exceptions);
        }
        let mut rounded_exponent = top.max(minimum);
        let shift = rounded_exponent - fraction_bits as i32 - exponent;
        let mut significand = magnitude.window(shift, fraction_bits + 1);
        let inexact = magnitude.any_below(shift);
        let increment = match control.rounding {
            Rounding::NearestEven => {
                magnitude.bit(shift - 1) && (magnitude.any_below(shift - 1) || significand & 1 != 0)
            }
            Rounding::Positive => inexact && !negative,
            Rounding::Negative => inexact && negative,
            Rounding::Zero => false,
        };
        significand += u64::from(increment);
        if significand == hidden << 1 {
            significand >>= 1;
            rounded_exponent += 1;
        }
        if rounded_exponent > bias {
            exceptions.0 |= Exceptions::OVERFLOW.0 | Exceptions::INEXACT.0;
            let infinity = ((1_u64 << self.exponent_bits()) - 1) << fraction_bits;
            let infinite = match control.rounding {
                Rounding::NearestEven => true,
                Rounding::Positive => !negative,
                Rounding::Negative => negative,
                Rounding::Zero => false,
            };
            return self.outcome(sign | if infinite { infinity } else { infinity - 1 }, exceptions);
        }
        if inexact {
            exceptions.0 |= Exceptions::INEXACT.0;
            if tiny {
                exceptions.0 |= Exceptions::UNDERFLOW.0;
            }
        }
        let bits = if significand < hidden {
            significand
        } else {
            ((rounded_exponent + bias) as u64) << fraction_bits | (significand - hidden)
        };
        self.outcome(sign | bits, exceptions)
    }
}

pub(crate) enum ComparisonMode {
    Quiet,
    Signaling,
}

pub(crate) enum Relation {
    Equal,
    Less,
    Greater,
    Unordered,
}

impl Relation {
    pub(crate) fn nzcv(self) -> u8 {
        match self {
            Self::Equal => 0b0110,
            Self::Less => 0b1000,
            Self::Greater => 0b0010,
            Self::Unordered => 0b0011,
        }
    }
}

pub(crate) struct Comparison {
    pub(crate) relation: Relation,
    pub(crate) exceptions: Exceptions,
}

impl RawFloat {
    pub(crate) fn compare(self, right: Self, mode: ComparisonMode, control: Control) -> Comparison {
        let mut exceptions = Exceptions::default();
        let left = self.unpack(&control, &mut exceptions);
        let right = right.unpack(&control, &mut exceptions);
        if [&left, &right]
            .iter()
            .any(|value| matches!(value.class, Class::QuietNaN | Class::SignalingNaN))
        {
            if matches!(mode, ComparisonMode::Signaling)
                || [&left, &right].iter().any(|value| value.class == Class::SignalingNaN)
            {
                exceptions.0 |= Exceptions::INVALID.0;
            }
            return Comparison {
                relation: Relation::Unordered,
                exceptions,
            };
        }
        let magnitude = |operand: &Operand| {
            if operand.class == Class::Finite && operand.significand == 0 {
                0
            } else {
                operand.bits & ((1_u64 << (self.fraction_bits() + self.exponent_bits())) - 1)
            }
        };
        let a = magnitude(&left);
        let b = magnitude(&right);
        let relation = if (a == 0 && b == 0) || (left.negative == right.negative && a == b) {
            Relation::Equal
        } else if left.negative != right.negative {
            if left.negative {
                Relation::Less
            } else {
                Relation::Greater
            }
        } else if (a < b) ^ left.negative {
            Relation::Less
        } else {
            Relation::Greater
        };
        Comparison { relation, exceptions }
    }
}

pub(crate) enum RawInteger {
    Signed32(i32),
    Unsigned32(u32),
    Signed64(i64),
    Unsigned64(u64),
}

impl RawFloat {
    pub(crate) fn convert_integer(self, integer: RawInteger, control: Control) -> Outcome {
        let (negative, magnitude) = match integer {
            RawInteger::Signed32(value) => (value < 0, u64::from(value.unsigned_abs())),
            RawInteger::Unsigned32(value) => (false, u64::from(value)),
            RawInteger::Signed64(value) => (value < 0, value.unsigned_abs()),
            RawInteger::Unsigned64(value) => (false, value),
        };
        if magnitude == 0 {
            return self.outcome(0, Exceptions::default());
        }
        self.round_arithmetic(
            Magnitude::shifted(u128::from(magnitude), 0),
            0,
            negative,
            control,
            Exceptions::default(),
        )
    }

    pub(crate) fn convert_precision(self, dest: Self, control: Control) -> Outcome {
        let mut exceptions = Exceptions::default();
        let operand = self.unpack(&control, &mut exceptions);
        let dest_fraction = dest.fraction_bits();
        let dest_hidden = 1_u64 << dest_fraction;
        let dest_infinity = ((1_u64 << dest.exponent_bits()) - 1) << dest_fraction;
        let dest_default_nan = dest_infinity | (dest_hidden >> 1);
        let dest_sign = dest_hidden << dest.exponent_bits();
        let signed = |bits, negative| bits | if negative { dest_sign } else { 0 };
        if matches!(operand.class, Class::QuietNaN | Class::SignalingNaN) {
            if operand.class == Class::SignalingNaN {
                exceptions.0 |= Exceptions::INVALID.0;
            }
            let bits = if control.default_nan {
                dest_default_nan
            } else {
                let source_fraction = self.fraction_bits();
                let payload = if dest_fraction >= source_fraction {
                    (operand.bits & ((1_u64 << source_fraction) - 1)) << (dest_fraction - source_fraction)
                } else {
                    (operand.bits & ((1_u64 << source_fraction) - 1)) >> (source_fraction - dest_fraction)
                };
                signed(dest_infinity | payload | (dest_hidden >> 1), operand.negative)
            };
            return dest.outcome(bits, exceptions);
        }
        if operand.class == Class::Infinity {
            return dest.outcome(signed(dest_infinity, operand.negative), exceptions);
        }
        if operand.significand == 0 {
            return dest.outcome(signed(0, operand.negative), exceptions);
        }
        dest.round_arithmetic(
            Magnitude::shifted(u128::from(operand.significand), 0),
            operand.exponent,
            operand.negative,
            control,
            exceptions,
        )
    }
}
