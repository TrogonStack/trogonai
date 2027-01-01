use super::capture::Capture;
use super::constants::MAX_ATTEMPTS;
use super::custody_error::SnapshotCustodyError;
use super::record::CustodyRecord;
use super::store::SnapshotCustody;
use super::stored::Stored;
use crate::DaytonaApi;

impl SnapshotCustody {
    /// A lost create acknowledgement stays quarantined. An accepted image must be seen before a 404 can settle it.
    pub(crate) async fn cleanup(&self, api: &DaytonaApi, source: &str) -> Result<DaytonaApi, SnapshotCustodyError> {
        let mut stored = self.close(api, source).await?;
        for (name, capture) in stored.record.captures.clone() {
            let id = match &capture {
                Capture::Intent => return Err(SnapshotCustodyError::Quarantined),
                Capture::Kept { .. } | Capture::Deleted { .. } => continue,
                Capture::Accepted { id } | Capture::Observed { id } => id,
            };
            if let Some(image) = api.image_by_id(id).await? {
                if image.id != *id || image.name != name || !image.is_capture() {
                    return Err(SnapshotCustodyError::OwnershipChanged);
                }
                if matches!(capture, Capture::Accepted { .. }) {
                    if !api.captured_from(&image, source).await? {
                        return Err(SnapshotCustodyError::OwnershipChanged);
                    }
                    self.observe(source, &name, &image, false).await?;
                    stored = self.load(source).await?.ok_or(SnapshotCustodyError::Missing)?;
                    if !matches!(stored.record.captures.get(&name), Some(Capture::Observed { id: held }) if held == id)
                    {
                        return Err(SnapshotCustodyError::OwnershipChanged);
                    }
                }
                api.delete_snapshot(id).await?;
                if api.image_by_id(id).await?.is_some() {
                    return Err(SnapshotCustodyError::DeletionUnconfirmed);
                }
            } else if matches!(capture, Capture::Accepted { .. }) {
                return Err(SnapshotCustodyError::NotYetVisible);
            }
            stored.record.captures.insert(name, Capture::Deleted { id: id.clone() });
            stored = self.save(stored).await?;
        }
        Ok(api.clone())
    }

    pub(crate) async fn source_cleanup_api(
        &self,
        api: &DaytonaApi,
        source: &str,
    ) -> Result<DaytonaApi, SnapshotCustodyError> {
        let stored = self.load(source).await?.ok_or(SnapshotCustodyError::Missing)?;
        Self::verify_project(api, &stored.record).await?;
        Ok(api.clone())
    }

    async fn close(&self, api: &DaytonaApi, source: &str) -> Result<Stored, SnapshotCustodyError> {
        for _ in 0..MAX_ATTEMPTS {
            match self.load(source).await? {
                Some(mut stored) => {
                    Self::verify_project(api, &stored.record).await?;
                    if stored.record.closed {
                        return Ok(stored);
                    }
                    stored.record.closed = true;
                    if let Ok(stored) = self.save(stored).await {
                        return Ok(stored);
                    }
                }
                None => {
                    let project = match api.find_sandbox(source).await? {
                        Some(sandbox) if sandbox.id == source => Some(api.current_project().await?),
                        Some(_) => return Err(SnapshotCustodyError::SourceUnconfirmed),
                        None => None,
                    };
                    let record = CustodyRecord::new(&self.origin, source, project, true);
                    if let Ok(stored) = self.create(record).await {
                        return Ok(stored);
                    }
                }
            }
        }
        Err(SnapshotCustodyError::FenceLost)
    }

    async fn verify_project(api: &DaytonaApi, record: &CustodyRecord) -> Result<(), SnapshotCustodyError> {
        if let Some(project) = &record.project
            && api.current_project().await? != *project
        {
            return Err(SnapshotCustodyError::SourceMismatch);
        }
        Ok(())
    }
}
