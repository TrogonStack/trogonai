#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Mode {
    User = 0,
    KernelThread = 4,
    #[default]
    KernelHandler = 5,
}

impl Mode {
    pub fn from_pstate(pstate: u64) -> Option<Self> {
        match pstate & 31 {
            0 => Some(Self::User),
            4 => Some(Self::KernelThread),
            5 => Some(Self::KernelHandler),
            _ => None,
        }
    }

    pub fn uses_sp0(self) -> bool {
        self != Self::KernelHandler
    }

    pub fn is_user(self) -> bool {
        self == Self::User
    }
}
