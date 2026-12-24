use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum SnapshotRequest<'a> {
    Snapshot { id: &'a str, guest_synced: bool },
}

#[cfg(test)]
mod tests;
