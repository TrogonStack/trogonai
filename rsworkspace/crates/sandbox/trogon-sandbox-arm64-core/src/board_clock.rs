/// Architectural counter frequency advertised through CNTFRQ_EL0.
///
/// Cold-boot Darwin guests select the ARM generic timer at 1 GHz. Linux,
/// firmware-only boots, and every legacy snapshot stay on the historical 1 MHz
/// board clock. One retired instruction or idle wait still advances one tick.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum BoardClockSource {
    #[default]
    LegacyOneMhz = 0,
    DarwinGenericOneGhz = 1,
}

impl BoardClockSource {
    pub(crate) const fn hertz(self) -> u64 {
        match self {
            Self::LegacyOneMhz => 1_000_000,
            Self::DarwinGenericOneGhz => 1_000_000_000,
        }
    }

    pub(crate) const fn snapshot_magic(self) -> &'static [u8; 8] {
        match self {
            Self::LegacyOneMhz => b"TRGARM24",
            Self::DarwinGenericOneGhz => b"TRGARM25",
        }
    }

    pub(crate) fn from_snapshot(tag: u64) -> Result<Self, crate::Fault> {
        match tag {
            1 => Ok(Self::DarwinGenericOneGhz),
            _ => Err(crate::Fault::Snapshot),
        }
    }
}
