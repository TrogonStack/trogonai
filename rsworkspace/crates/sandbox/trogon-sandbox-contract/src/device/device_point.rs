use crate::DevicePointError;
use crate::device::device_point_wire::DevicePointWire;
use serde::{Deserialize, Serialize};

/// A screen coordinate in pixels.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(try_from = "DevicePointWire")]
pub struct DevicePoint {
    x: u32,
    y: u32,
}

impl DevicePoint {
    pub const MAX_COORDINATE: u32 = 100_000;

    pub fn new(x: u32, y: u32) -> Result<Self, DevicePointError> {
        if x <= Self::MAX_COORDINATE && y <= Self::MAX_COORDINATE {
            Ok(Self { x, y })
        } else {
            Err(DevicePointError::OutOfRange {
                max: Self::MAX_COORDINATE,
            })
        }
    }

    pub fn x(self) -> u32 {
        self.x
    }

    pub fn y(self) -> u32 {
        self.y
    }
}

impl TryFrom<DevicePointWire> for DevicePoint {
    type Error = DevicePointError;

    fn try_from(wire: DevicePointWire) -> Result<Self, Self::Error> {
        Self::new(wire.x, wire.y)
    }
}
