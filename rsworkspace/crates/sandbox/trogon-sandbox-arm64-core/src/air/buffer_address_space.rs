use super::AirError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BufferAddressSpace {
    Device,
    Constant,
}

impl TryFrom<u64> for BufferAddressSpace {
    type Error = AirError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Device),
            2 => Ok(Self::Constant),
            _ => Err(AirError::Unsupported),
        }
    }
}
