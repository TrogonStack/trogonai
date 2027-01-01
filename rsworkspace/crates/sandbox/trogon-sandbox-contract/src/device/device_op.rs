use crate::{
    DeviceAppIdentifier, DeviceAppSource, DeviceButton, DeviceDuration, DeviceSequence, DeviceSwipePath,
    DeviceTapTarget, DeviceTypedText, DeviceUrl,
};
use serde::{Deserialize, Serialize};

/// One normalized operation on a device, tagged by `op`.
///
/// An operation that changes the device carries its position within the control holder's term. Reading the device
/// and moving control carry none.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
pub enum DeviceOp {
    Describe,
    Snapshot,
    Tap {
        target: DeviceTapTarget,
        sequence: DeviceSequence,
    },
    Swipe {
        path: DeviceSwipePath,
        duration: DeviceDuration,
        sequence: DeviceSequence,
    },
    TypeText {
        text: DeviceTypedText,
        sequence: DeviceSequence,
    },
    PressButton {
        button: DeviceButton,
        sequence: DeviceSequence,
    },
    OpenUrl {
        url: DeviceUrl,
        sequence: DeviceSequence,
    },
    InstallApp {
        source: DeviceAppSource,
        sequence: DeviceSequence,
    },
    LaunchApp {
        app_id: DeviceAppIdentifier,
        sequence: DeviceSequence,
    },
    TerminateApp {
        app_id: DeviceAppIdentifier,
        sequence: DeviceSequence,
    },
    Screenshot,
    StartRecording {
        sequence: DeviceSequence,
    },
    StopRecording {
        sequence: DeviceSequence,
    },
    TakeControl,
    ReleaseControl,
}

impl DeviceOp {
    /// The position of an operation that changes the device, and `None` for every other operation.
    pub fn sequence(&self) -> Option<DeviceSequence> {
        match self {
            Self::Describe | Self::Snapshot | Self::Screenshot | Self::TakeControl | Self::ReleaseControl => None,
            Self::Tap { sequence, .. }
            | Self::Swipe { sequence, .. }
            | Self::TypeText { sequence, .. }
            | Self::PressButton { sequence, .. }
            | Self::OpenUrl { sequence, .. }
            | Self::InstallApp { sequence, .. }
            | Self::LaunchApp { sequence, .. }
            | Self::TerminateApp { sequence, .. }
            | Self::StartRecording { sequence }
            | Self::StopRecording { sequence } => Some(*sequence),
        }
    }

    pub fn changes_device(&self) -> bool {
        self.sequence().is_some()
    }
}
