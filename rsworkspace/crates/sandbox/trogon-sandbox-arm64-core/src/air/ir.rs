#[derive(Clone, Debug)]
pub(super) enum Type {
    Void,
    Int(u64),
    Float,
    Other,
    Pointer { element: u64, space: u64 },
    Array { length: u64, element: u64 },
    Vector { lanes: u64, element: u64 },
    Function { result: u64, params: Vec<u64> },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Coordinate {
    Global,
    Local,
    Group,
}

impl Coordinate {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Global => "gid",
            Self::Local => "lid",
            Self::Group => "wid",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Value {
    Other,
    Undefined(u64),
    Workgroup { element: u64, initializer: usize },
    Barrier { signature: u64 },
    Fma { signature: u64 },
    UIntToFloat { signature: u64 },
    FloatToUInt { signature: u64 },
    FastSqrt { signature: u64 },
    FastClamp { signature: u64 },
    FastCos { signature: u64 },
    FastFmin { signature: u64 },
    Integer(u64),
    Boolean(bool),
    Float(u32),
    Coordinate(Coordinate, u8),
    Pointer { binding: u32 },
}
