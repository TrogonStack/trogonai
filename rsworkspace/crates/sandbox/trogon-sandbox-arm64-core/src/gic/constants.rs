pub(crate) const DISTRIBUTOR: u64 = 0x0800_0000;
pub(crate) const REDISTRIBUTOR: u64 = 0x080a_0000;
pub(super) const SGI_FRAME: u64 = REDISTRIBUTOR + 0x1_0000;
pub(super) const INTERRUPTS: usize = 128;
pub(super) const SPURIOUS: u32 = 1023;
pub(super) const PRIORITY_MASK: u8 = 0xf8;
pub(super) const AFFINITY: u64 = 0xff_ffff | (0xff << 32);
pub(super) const ROUTE_ANY: u64 = 1 << 31;
