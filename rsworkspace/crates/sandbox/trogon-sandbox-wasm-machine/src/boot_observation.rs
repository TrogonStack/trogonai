use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RootMount {
    Unavailable,
    NotPublished,
    ReadOnly,
    Writable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CurrentProc {
    Unavailable,
    Kernel,
    PidOne,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CurrentTask {
    Unavailable,
    Kernel,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    None,
    Uninitialized,
    Pointer,
    Translation,
    Permission,
    Missing,
    Budget,
    Code,
    RoRange,
    RoAlignment,
    RoZone,
    Owner,
    ProcRange,
    ProcZone,
    RootPointer,
    NotRootVnode,
    NotDirectoryVnode,
    MountPointer,
    NotRootMount,
    RootChanged,
    MountChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ObservationStatus {
    Observed,
    MissingExport,
    WrongSignature,
    InvalidVersion,
    InvalidEnum,
    InvalidReserved,
    InvalidCombination,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct BootObservation {
    status: ObservationStatus,
    root: RootMount,
    proc: CurrentProc,
    task: CurrentTask,
    root_refusal: Refusal,
    owner_refusal: Refusal,
    #[serde(skip_serializing_if = "Option::is_none")]
    name_hint: Option<NameHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name_refusal: Option<NameRefusal>,
}

impl BootObservation {
    pub const MAX_JSON_BYTES: usize = 159;
    pub const MAX_V2_JSON_BYTES: usize = 220;
    pub fn not_supported() -> Self {
        Self::refused(ObservationStatus::MissingExport)
    }
    pub(crate) fn refused(status: ObservationStatus) -> Self {
        Self {
            status,
            root: RootMount::Unavailable,
            proc: CurrentProc::Unavailable,
            task: CurrentTask::Unavailable,
            root_refusal: Refusal::None,
            owner_refusal: Refusal::None,
            name_hint: None,
            name_refusal: None,
        }
    }
    pub(crate) fn decode(word: i64) -> Self {
        let bytes = word.to_le_bytes();
        if bytes[0] != 1 {
            return Self::refused(ObservationStatus::InvalidVersion);
        }
        if bytes[6] != 0 || bytes[7] != 0 {
            return Self::refused(ObservationStatus::InvalidReserved);
        }
        let (Some(root), Some(proc), Some(task), Some(root_refusal), Some(owner_refusal)) = (
            RootMount::from_byte(bytes[1]),
            CurrentProc::from_byte(bytes[2]),
            CurrentTask::from_byte(bytes[3]),
            Refusal::from_byte(bytes[4]),
            Refusal::from_byte(bytes[5]),
        ) else {
            return Self::refused(ObservationStatus::InvalidEnum);
        };
        let root_valid = (root == RootMount::Unavailable) == (root_refusal != Refusal::None);
        let owner_valid = if owner_refusal == Refusal::None {
            task != CurrentTask::Unavailable
        } else {
            proc == CurrentProc::Unavailable && task == CurrentTask::Unavailable
        };
        if !root_valid || !owner_valid {
            return Self::refused(ObservationStatus::InvalidCombination);
        }
        Self {
            status: ObservationStatus::Observed,
            root,
            proc,
            task,
            root_refusal,
            owner_refusal,
            name_hint: None,
            name_refusal: None,
        }
    }
}

#[cfg(test)]
mod tests;

impl RootMount {
    fn from_byte(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Unavailable,
            1 => Self::NotPublished,
            2 => Self::ReadOnly,
            3 => Self::Writable,
            _ => return None,
        })
    }
}

impl CurrentProc {
    fn from_byte(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Unavailable,
            1 => Self::Kernel,
            2 => Self::PidOne,
            3 => Self::Other,
            _ => return None,
        })
    }
}

impl CurrentTask {
    fn from_byte(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Unavailable,
            1 => Self::Kernel,
            2 => Self::Other,
            _ => return None,
        })
    }
}

impl Refusal {
    fn from_byte(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::None,
            1 => Self::Uninitialized,
            2 => Self::Pointer,
            3 => Self::Translation,
            4 => Self::Permission,
            5 => Self::Missing,
            6 => Self::Budget,
            7 => Self::Code,
            8 => Self::RoRange,
            9 => Self::RoAlignment,
            10 => Self::RoZone,
            11 => Self::Owner,
            12 => Self::ProcRange,
            13 => Self::ProcZone,
            14 => Self::RootPointer,
            15 => Self::NotRootVnode,
            16 => Self::NotDirectoryVnode,
            17 => Self::MountPointer,
            18 => Self::NotRootMount,
            19 => Self::RootChanged,
            20 => Self::MountChanged,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum NameHint {
    Unavailable,
    Launchd,
    Launchctl,
    ManagedInitPrefix,
    ActorAgentPrefix,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum NameRefusal {
    None,
    Uninitialized,
    OwnerUnavailable,
    ProcRange,
    Pointer,
    Translation,
    Permission,
    Missing,
    Budget,
    Code,
    MissingNul,
    Empty,
}

impl NameHint {
    fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::Unavailable,
            1 => Self::Launchd,
            2 => Self::Launchctl,
            3 => Self::ManagedInitPrefix,
            4 => Self::ActorAgentPrefix,
            5 => Self::Other,
            _ => return None,
        })
    }
}
impl NameRefusal {
    fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::None,
            1 => Self::Uninitialized,
            2 => Self::OwnerUnavailable,
            3 => Self::ProcRange,
            4 => Self::Pointer,
            5 => Self::Translation,
            6 => Self::Permission,
            7 => Self::Missing,
            8 => Self::Budget,
            9 => Self::Code,
            10 => Self::MissingNul,
            11 => Self::Empty,
            _ => return None,
        })
    }
}
impl BootObservation {
    pub(crate) fn decode_v2(word: i64) -> Self {
        let mut bytes = word.to_le_bytes();
        if bytes[0] != 2 {
            return Self::refused(ObservationStatus::InvalidVersion);
        }
        let (Some(name), Some(reason)) = (NameHint::from_byte(bytes[6]), NameRefusal::from_byte(bytes[7])) else {
            return Self::refused(ObservationStatus::InvalidEnum);
        };
        bytes[0] = 1;
        bytes[6] = 0;
        bytes[7] = 0;
        let mut base = Self::decode(i64::from_le_bytes(bytes));
        if base.status != ObservationStatus::Observed {
            return base;
        }
        let owner_known = base.proc != CurrentProc::Unavailable && base.owner_refusal == Refusal::None;
        let valid = match reason {
            NameRefusal::None => name != NameHint::Unavailable && owner_known,
            NameRefusal::Uninitialized => {
                name == NameHint::Unavailable
                    && base.root_refusal == Refusal::Uninitialized
                    && base.owner_refusal == Refusal::Uninitialized
            }
            NameRefusal::OwnerUnavailable => name == NameHint::Unavailable && !owner_known,
            _ => name == NameHint::Unavailable && owner_known,
        };
        if !valid {
            return Self::refused(ObservationStatus::InvalidCombination);
        }
        base.name_hint = Some(name);
        base.name_refusal = Some(reason);
        base
    }
}
