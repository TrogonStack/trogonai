use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum HostEvent<'a> {
    Running { control_port: u16 },
    Stopped,
    SnapshotRefused { id: &'a str, reason: &'a str },
    SnapshotSaved { id: &'a str },
}

#[cfg(test)]
mod tests;
