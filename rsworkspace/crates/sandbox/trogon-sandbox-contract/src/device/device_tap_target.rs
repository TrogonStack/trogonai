use crate::{DeviceElementReference, DevicePoint};
use serde::{Deserialize, Serialize};

/// A tap target from the latest accessibility snapshot or a screen coordinate, tagged by `kind`.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum DeviceTapTarget {
    Element { element: DeviceElementReference },
    Point { point: DevicePoint },
}
