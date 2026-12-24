use super::{
    dispatch::{DispatchKind, Opcode},
    extend, rotate,
};

#[derive(Clone, Copy)]
pub(super) enum Shift {
    Left,
    LogicalRight,
    ArithmeticRight,
    RotateRight,
}

impl Shift {
    fn new(bits: u32) -> Self {
        match bits {
            0 => Self::Left,
            1 => Self::LogicalRight,
            2 => Self::ArithmeticRight,
            _ => Self::RotateRight,
        }
    }

    pub(super) fn apply(self, value: u64, amount: u32, width: u32) -> u64 {
        match self {
            Self::Left => value << amount,
            Self::LogicalRight => value >> amount,
            Self::ArithmeticRight => ((extend(value, width) as i64) >> amount) as u64,
            Self::RotateRight => rotate(value, amount, width),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum LogicalKind {
    And,
    Or,
    Xor,
    AndFlags,
}

impl LogicalKind {
    fn new(bits: u32) -> Self {
        match bits {
            0 => Self::And,
            1 => Self::Or,
            2 => Self::Xor,
            _ => Self::AndFlags,
        }
    }

    pub(super) fn apply(self, lhs: u64, rhs: u64) -> u64 {
        match self {
            Self::And | Self::AndFlags => lhs & rhs,
            Self::Or => lhs | rhs,
            Self::Xor => lhs ^ rhs,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum BitfieldKind {
    Signed,
    Insert,
    Unsigned,
}

#[derive(Clone, Copy)]
pub(super) enum ShiftedKind {
    Arithmetic { subtract: bool, flags: bool },
    Logical { kind: LogicalKind, invert: bool },
}

#[derive(Clone, Copy)]
pub(super) enum Operands {
    Fallback,
    UnsignedOffset,
    Invalid,
    VariableShift(Shift),
    Bitfield {
        r: u8,
        s: u8,
        opc: BitfieldKind,
        write: u64,
        top_mask: u64,
    },
    LogicalImmediate {
        bitmask: u64,
        kind: LogicalKind,
    },
    Extract(u8),
    AddSubImmediate {
        imm: u64,
        subtract: bool,
        flags: bool,
    },
    ShiftedRegister {
        shift: Shift,
        amount: u8,
        kind: ShiftedKind,
    },
}

#[derive(Clone, Copy)]
pub(super) struct Decoded {
    pub dst: u8,
    pub src: u8,
    pub other: u8,
    pub width: u8,
    pub mask: u64,
    pub operands: Operands,
}

impl Decoded {
    pub(super) fn new(op: u32) -> Self {
        let opcode = Opcode::new(op);
        let op = opcode.bits();
        let width = if op >> 31 != 0 { 64 } else { 32 };
        let mut decoded = Self {
            dst: (op & 31) as u8,
            src: ((op >> 5) & 31) as u8,
            other: ((op >> 16) & 31) as u8,
            width: width as u8,
            mask: u64::MAX >> (64 - width),
            operands: Operands::Invalid,
        };
        decoded.operands = match opcode.classify() {
            None if op & 0x3b00_0000 == 0x3900_0000 => Operands::UnsignedOffset,
            None => Operands::Fallback,
            Some(DispatchKind::VariableShift) => Operands::VariableShift(Shift::new((op >> 10) & 3)),
            Some(DispatchKind::Bitfield) => {
                let r = (op >> 16) & 63;
                let s = (op >> 10) & 63;
                let opc = (op >> 29) & 3;
                if r >= width || s >= width || (op >> 22) & 1 != op >> 31 || opc == 3 {
                    return decoded;
                }
                Operands::Bitfield {
                    r: r as u8,
                    s: s as u8,
                    opc: match opc {
                        0 => BitfieldKind::Signed,
                        1 => BitfieldKind::Insert,
                        _ => BitfieldKind::Unsigned,
                    },
                    write: rotate(u64::MAX >> (63 - s), r, width),
                    top_mask: u64::MAX >> (63 - (s.wrapping_sub(r) & (width - 1))),
                }
            }
            Some(DispatchKind::LogicalImmediate) => {
                let n = (op >> 22) & 1;
                let imms = (op >> 10) & 63;
                let encoded = (n << 6) | (!imms & 63);
                if width == 32 && n != 0 || encoded < 2 {
                    return decoded;
                }
                let bits = 1u32 << encoded.ilog2();
                let last = imms & (bits - 1);
                if last == bits - 1 {
                    return decoded;
                }
                let r = ((op >> 16) & 63) & (bits - 1);
                let elem_mask = u64::MAX >> (64 - bits);
                let ones = u64::MAX >> (63 - last);
                let element = ((ones >> r) | (ones << ((bits - r) & (bits - 1)))) & elem_mask;
                let mut bitmask = 0;
                for i in (0..width).step_by(bits as usize) {
                    bitmask |= element << i;
                }
                Operands::LogicalImmediate {
                    bitmask,
                    kind: LogicalKind::new((op >> 29) & 3),
                }
            }
            Some(DispatchKind::Extract) => {
                let shift = (op >> 10) & 63;
                if ((op >> 22) & 1) != (op >> 31) || shift >= width {
                    return decoded;
                }
                Operands::Extract(shift as u8)
            }
            Some(DispatchKind::AddSubImmediate) => Operands::AddSubImmediate {
                imm: u64::from((op >> 10) & 4095) << (((op >> 22) & 1) * 12),
                subtract: op & (1 << 30) != 0,
                flags: op & (1 << 29) != 0,
            },
            Some(DispatchKind::ShiftedRegister) => {
                let is_add = op & 0x0100_0000 != 0;
                let amount = (op >> 10) & 63;
                let shift = (op >> 22) & 3;
                if amount >= width || is_add && shift == 3 {
                    return decoded;
                }
                Operands::ShiftedRegister {
                    shift: Shift::new(shift),
                    amount: amount as u8,
                    kind: if is_add {
                        ShiftedKind::Arithmetic {
                            subtract: op & (1 << 30) != 0,
                            flags: op & (1 << 29) != 0,
                        }
                    } else {
                        ShiftedKind::Logical {
                            kind: LogicalKind::new((op >> 29) & 3),
                            invert: op & (1 << 21) != 0,
                        }
                    },
                }
            }
        };
        decoded
    }
}
