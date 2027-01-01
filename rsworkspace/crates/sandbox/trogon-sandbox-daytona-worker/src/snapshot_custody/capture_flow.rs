use super::capture::Capture;
use super::constants::{MAX_ATTEMPTS, MAX_CAPTURES};
use super::custody_error::SnapshotCustodyError;
use super::record::{CustodyRecord, validate_name};
use super::store::SnapshotCustody;
use crate::{DaytonaApi, SnapshotRecord};

impl SnapshotCustody {
    /// Persist an intent only after confirming that the source and the free image name belong to the same project.
    pub(crate) async fn begin(&self, api: &DaytonaApi, source: &str, name: &str) -> Result<(), SnapshotCustodyError> {
        validate_name(name)?;
        let project = api.current_project().await?;
        if api.get_sandbox(source).await?.id != source {
            return Err(SnapshotCustodyError::SourceUnconfirmed);
        }
        let mut stored = match self.load(source).await? {
            Some(stored) => stored,
            None => {
                self.create(CustodyRecord::new(&self.origin, source, Some(project.clone()), false))
                    .await?
            }
        };
        if stored.record.project.as_ref() != Some(&project) || stored.record.closed {
            return Err(SnapshotCustodyError::SourceClosedOrMoved);
        }
        if stored.record.captures.len() >= MAX_CAPTURES || stored.record.captures.contains_key(name) {
            return Err(SnapshotCustodyError::CaptureReserved);
        }
        if api.find_snapshot(name).await?.is_some() {
            return Err(SnapshotCustodyError::NameExists);
        }
        stored.record.captures.insert(name.to_owned(), Capture::Intent);
        self.save(stored).await?;
        Ok(())
    }

    pub(crate) async fn acknowledge(&self, source: &str, name: &str, id: &str) -> Result<(), SnapshotCustodyError> {
        for _ in 0..MAX_ATTEMPTS {
            let mut stored = self.load(source).await?.ok_or(SnapshotCustodyError::Missing)?;
            let capture = stored
                .record
                .captures
                .get_mut(name)
                .ok_or(SnapshotCustodyError::IntentMissing)?;
            match capture {
                Capture::Intent => *capture = Capture::Accepted { id: id.to_owned() },
                Capture::Accepted { id: known } if known == id => return Ok(()),
                _ => return Err(SnapshotCustodyError::NotEligible),
            }
            if self.save(stored).await.is_ok() {
                return Ok(());
            }
        }
        Err(SnapshotCustodyError::AcknowledgementLost)
    }

    /// The accepted image ID is durable before polling. A closed source retains even a ready image for cleanup.
    pub(crate) async fn observe(
        &self,
        source: &str,
        name: &str,
        snapshot: &SnapshotRecord,
        keep: bool,
    ) -> Result<(), SnapshotCustodyError> {
        for _ in 0..MAX_ATTEMPTS {
            let mut stored = self.load(source).await?.ok_or(SnapshotCustodyError::Missing)?;
            let closed = stored.record.closed;
            let capture = stored
                .record
                .captures
                .get_mut(name)
                .ok_or(SnapshotCustodyError::IntentMissing)?;
            if capture.id() != Some(snapshot.id.as_str()) || snapshot.name != name || !snapshot.is_capture() {
                return Err(SnapshotCustodyError::OwnershipChanged);
            }
            if matches!(capture, Capture::Deleted { .. } | Capture::Kept { .. }) {
                return Err(SnapshotCustodyError::AlreadyStarted);
            }
            if matches!(capture, Capture::Observed { .. }) && !keep {
                return Ok(());
            }
            let id = snapshot.id.clone();
            *capture = if keep && !closed {
                Capture::Kept { id }
            } else {
                Capture::Observed { id }
            };
            if self.save(stored).await.is_ok() {
                if keep && closed {
                    return Err(SnapshotCustodyError::PublicationRefused);
                }
                return Ok(());
            }
        }
        Err(SnapshotCustodyError::BindingLost)
    }
}
