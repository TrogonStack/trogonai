use crate::{DevicePoint, DeviceSwipePathError};
use serde::{Deserialize, Serialize};

/// The complete path of one swipe gesture.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<DevicePoint>", into = "Vec<DevicePoint>")]
pub struct DeviceSwipePath(Vec<DevicePoint>);

impl DeviceSwipePath {
    pub const MAX_POINTS: usize = 1024;

    pub fn new(points: Vec<DevicePoint>) -> Result<Self, DeviceSwipePathError> {
        if points.len() < 2 {
            return Err(DeviceSwipePathError::TooShort);
        }
        if points.len() > Self::MAX_POINTS {
            return Err(DeviceSwipePathError::TooLong { max: Self::MAX_POINTS });
        }
        Ok(Self(points))
    }

    pub fn as_slice(&self) -> &[DevicePoint] {
        &self.0
    }
}

impl TryFrom<Vec<DevicePoint>> for DeviceSwipePath {
    type Error = DeviceSwipePathError;

    fn try_from(value: Vec<DevicePoint>) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<DeviceSwipePath> for Vec<DevicePoint> {
    fn from(value: DeviceSwipePath) -> Self {
        value.0
    }
}
