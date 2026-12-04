use crate::host_event::HostEvent;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(try_from = "String")]
pub(crate) struct SnapshotId(String);

impl TryFrom<String> for SnapshotId {
    type Error = &'static str;
    fn try_from(id: String) -> Result<Self, Self::Error> {
        if !(1..=64).contains(&id.len())
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("invalid snapshot id");
        }
        Ok(Self(id))
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Snapshot { id: SnapshotId, guest_synced: bool },
}

impl Request {
    pub(crate) fn refuse(&self, reason: &str) -> std::io::Result<()> {
        let Self::Snapshot { id, .. } = self;
        crate::emit(HostEvent::SnapshotRefused { id: &id.0, reason })
    }
}

#[cfg(target_os = "macos")]
mod store;
#[cfg(target_os = "macos")]
pub(crate) use store::Store;

#[cfg(target_os = "macos")]
pub(crate) fn saved(id: &SnapshotId) -> std::io::Result<()> {
    crate::emit(HostEvent::SnapshotSaved { id: &id.0 })
}

#[cfg(test)]
mod tests;
