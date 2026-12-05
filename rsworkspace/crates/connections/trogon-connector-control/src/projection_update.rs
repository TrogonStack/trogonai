use async_nats::jetstream::kv;
use bytes::Bytes;

pub(crate) async fn project<T>(
    bucket: &kv::Store,
    key: &str,
    value: &T,
    revision_of: impl Fn(&T) -> u64,
) -> Result<(), ProjectionUpdateError>
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq,
{
    let payload = Bytes::from(serde_json::to_vec(value)?);
    let revision = revision_of(value);
    for _ in 0..8 {
        if let Some(current) = bucket
            .entry(key)
            .await?
            .filter(|entry| entry.operation == kv::Operation::Put)
        {
            let stored = serde_json::from_slice::<T>(&current.value)?;
            match revision_of(&stored).cmp(&revision) {
                std::cmp::Ordering::Greater => return Ok(()),
                std::cmp::Ordering::Equal if stored == *value => return Ok(()),
                std::cmp::Ordering::Equal => return Err(ProjectionUpdateError::RevisionConflict),
                std::cmp::Ordering::Less => {}
            }
            match bucket.update(key, payload.clone(), current.revision).await {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            match bucket.create(key, payload.clone()).await {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Err(ProjectionUpdateError::Contended)
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectionUpdateError {
    #[error("connector projection contains invalid data")]
    Codec(#[from] serde_json::Error),
    #[error("could not read connector projection")]
    Read(#[from] kv::EntryError),
    #[error("could not create connector projection entry")]
    Create(#[from] kv::CreateError),
    #[error("could not update connector projection entry")]
    Update(#[from] kv::UpdateError),
    #[error("projection contents conflict at the same event revision")]
    RevisionConflict,
    #[error("projection entry stayed contended")]
    Contended,
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogon_nats::test_support::JetStreamTestServer;

    #[tokio::test]
    async fn an_older_writer_cannot_regress_a_projection() {
        let server = JetStreamTestServer::start().await;
        let bucket = server
            .jetstream()
            .await
            .create_key_value(kv::Config {
                bucket: "PROJECTION_VERSION_TEST".to_owned(),
                ..Default::default()
            })
            .await
            .expect("bucket");
        project(&bucket, "release", &(2_u64, "current".to_owned()), |row| row.0)
            .await
            .expect("current");
        project(&bucket, "release", &(1_u64, "stale".to_owned()), |row| row.0)
            .await
            .expect("stale");
        let actual = bucket.get("release").await.expect("get").expect("projection");
        assert_eq!(
            serde_json::from_slice::<(u64, String)>(&actual).expect("decode"),
            (2, "current".into())
        );
    }
}
