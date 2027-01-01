use crate::DeviceScreenSizeError;
use crate::device::device_screen_size_wire::DeviceScreenSizeWire;
use serde::{Deserialize, Serialize};

/// The device screen dimensions in pixels.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "DeviceScreenSizeWire")]
pub struct DeviceScreenSize {
    width: u32,
    height: u32,
}

impl DeviceScreenSize {
    pub const MAX_PIXELS: u32 = 100_000;

    pub fn new(width: u32, height: u32) -> Result<Self, DeviceScreenSizeError> {
        if (1..=Self::MAX_PIXELS).contains(&width) && (1..=Self::MAX_PIXELS).contains(&height) {
            Ok(Self { width, height })
        } else {
            Err(DeviceScreenSizeError::OutOfRange { max: Self::MAX_PIXELS })
        }
    }

    pub fn width(self) -> u32 {
        self.width
    }

    pub fn height(self) -> u32 {
        self.height
    }
}

impl TryFrom<DeviceScreenSizeWire> for DeviceScreenSize {
    type Error = DeviceScreenSizeError;

    fn try_from(wire: DeviceScreenSizeWire) -> Result<Self, Self::Error> {
        Self::new(wire.width, wire.height)
    }
}
