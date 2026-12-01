use super::*;

async fn source_identity(
    store: &PrivateStore,
    name: &str,
    file: &dyn trogonai_harness_host::PrivateFileHandle,
    observed: trogonai_harness_host::Stat,
) -> Result<(), ConversationStorageError> {
    if observed.inode == 0
        || observed.device == 0
        || file.stat().await.map_err(DurableError::Host)? != observed
        || store
            .handle()
            .stat_child(&managed_leaf(name).map_err(|_| ConversationStorageError::InvalidMetadata)?)
            .await
            .map_err(DurableError::Host)?
            != Some(observed)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(())
}

pub(super) async fn preimage(store: &PrivateStore) -> Result<FileImage, ConversationStorageError> {
    let Some(file) = open_session_file(store.handle().as_ref(), METADATA_PREIMAGE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)?
    else {
        return Ok(FileImage::Absent);
    };
    let stat = file.stat().await.map_err(DurableError::Host)?;
    if !stat.is_private_file() || stat.inode == 0 || stat.device == 0 {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let image = witness(store, METADATA_PREIMAGE)
        .await?
        .map_or(FileImage::Absent, FileImage::Present);
    if file.stat().await.map_err(DurableError::Host)? != stat
        || store
            .handle()
            .stat_child(&managed_leaf(METADATA_PREIMAGE).map_err(|_| ConversationStorageError::InvalidMetadata)?)
            .await
            .map_err(DurableError::Host)?
            != Some(stat)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    Ok(image)
}

pub(super) async fn validate_resource(
    store: &PrivateStore,
    intent: &ImportIntent,
) -> Result<(), ConversationStorageError> {
    let resource = intent.resource.ok_or(ConversationStorageError::MigrationIncomplete)?;
    validate_original_resource(intent, resource.target, resource.expected)?;
    let capturing = matches!(resource.target, ResourceTarget::MetadataPreimage);
    let source_name = if capturing { MANIFEST_FILE } else { METADATA_PREIMAGE };
    if !capturing && preimage(store).await? != FileImage::Present(resource.expected) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if witness(store, source_name).await? != Some(resource.expected) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let saved = preimage(store).await?;
    let Some(file) = open_session_file(store.handle().as_ref(), WRITE_RESOURCE, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)?
    else {
        // The exclusive rename may be durable before its descriptor-clear write.
        if capturing && saved != FileImage::Absent && saved != FileImage::Present(resource.expected) {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        return Ok(());
    };
    if capturing && saved != FileImage::Absent {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let stat = file.stat().await.map_err(DurableError::Host)?;
    if !stat.is_private_file() || stat.size > resource.expected.bytes || stat.inode == 0 || stat.device == 0 {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let source = open_session_file(store.handle().as_ref(), source_name, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)?
        .ok_or(ConversationStorageError::MigrationIncomplete)?;
    let source_stat = source.stat().await.map_err(DurableError::Host)?;
    source_identity(store, source_name, source.as_ref(), source_stat).await?;
    let mut offset = 0;
    while offset < stat.size {
        let count = (stat.size - offset).min(64 * 1024) as usize;
        let bytes = file.read_range(offset, count).await.map_err(DurableError::Host)?;
        let original = source.read_range(offset, count).await.map_err(DurableError::Host)?;
        if bytes.len() != count || bytes != original {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        offset = offset
            .checked_add(count as u64)
            .ok_or(ConversationStorageError::MigrationIncomplete)?;
    }
    if source.stat().await.map_err(DurableError::Host)? != source_stat
        || witness(store, source_name).await? != Some(resource.expected)
        || file.stat().await.map_err(DurableError::Host)? != stat
        || store
            .handle()
            .stat_child(&managed_leaf(WRITE_RESOURCE).map_err(|_| ConversationStorageError::InvalidMetadata)?)
            .await
            .map_err(DurableError::Host)?
            != Some(stat)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    source_identity(store, source_name, source.as_ref(), source_stat).await?;
    Ok(())
}

pub(super) async fn replace(
    store: &PrivateStore,
    intent: &mut ImportIntent,
    target: ResourceTarget,
    admitted: Option<&AdmittedMetadata>,
) -> Result<(), ConversationStorageError> {
    let FileImage::Present(expected) = intent.metadata.original else {
        return Err(ConversationStorageError::MigrationIncomplete);
    };
    validate_original_resource(intent, target, expected)?;
    let capturing = matches!(target, ResourceTarget::MetadataPreimage);
    let source_name = if capturing { MANIFEST_FILE } else { METADATA_PREIMAGE };
    if intent.resource.is_some()
        || entry_exists(store.handle().as_ref(), WRITE_RESOURCE).await?
        || (capturing && entry_exists(store.handle().as_ref(), METADATA_PREIMAGE).await?)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if let Some(admitted) = admitted {
        admitted.verify(store).await?;
    }
    if witness(store, source_name).await? != Some(expected)
        || (!capturing && preimage(store).await? != FileImage::Present(expected))
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let source = open_session_file(store.handle().as_ref(), source_name, OpenMode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::MigrationIncomplete)?
        .ok_or(ConversationStorageError::MigrationIncomplete)?;
    let source_stat = source.stat().await.map_err(DurableError::Host)?;
    source_identity(store, source_name, source.as_ref(), source_stat).await?;
    let destination = managed_leaf(target.name()).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    store.check_replaceable(&destination).await?;
    intent.resource = Some(WriteResource { target, expected });
    write_intent(store, intent).await?;
    let leaf = managed_leaf(WRITE_RESOURCE).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut file = match store
        .handle()
        .open_or_create_child_file(&leaf, Mode::PRIVATE_FILE)
        .await
        .map_err(DurableError::NotWritten)?
    {
        Opened::Created(file) => file,
        Opened::Existing(_) => return Err(ConversationStorageError::MigrationIncomplete),
    };
    file.set_permissions(Mode::PRIVATE_FILE)
        .await
        .map_err(|_| DurableError::PermissionsUnsupported)?;
    let initial = file.stat().await.map_err(DurableError::NotWritten)?;
    if !initial.is_private_file() || initial.size != 0 || initial.inode == 0 || initial.device == 0 {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    let mut offset = 0;
    let mut hash = ContentHasher::new();
    while offset < expected.bytes {
        let count = (expected.bytes - offset).min(64 * 1024) as usize;
        let bytes = source.read_range(offset, count).await.map_err(DurableError::Host)?;
        if bytes.len() != count {
            return Err(ConversationStorageError::MigrationIncomplete);
        }
        file.write_at(offset, &bytes).await.map_err(DurableError::NotWritten)?;
        hash.update(&bytes);
        offset = offset
            .checked_add(count as u64)
            .ok_or(ConversationStorageError::MigrationIncomplete)?;
    }
    file.sync().await.map_err(DurableError::NotWritten)?;
    let completed = file.stat().await.map_err(DurableError::NotWritten)?;
    if completed.inode != initial.inode
        || completed.device != initial.device
        || hash.finish() != expected.checksum
        || !completed.is_private_file()
        || completed.size != expected.bytes
        || source.stat().await.map_err(DurableError::Host)? != source_stat
        || witness(store, source_name).await? != Some(expected)
        || witness(store, WRITE_RESOURCE).await? != Some(expected)
        || store.handle().stat_child(&leaf).await.map_err(DurableError::Host)? != Some(completed)
    {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    if let Some(admitted) = admitted {
        admitted.verify(store).await?;
    }
    source_identity(store, source_name, source.as_ref(), source_stat).await?;
    drop(file);
    if capturing {
        store
            .handle()
            .rename_child_exclusive(&leaf, &destination)
            .await
            .map_err(DurableError::NotWritten)?;
    } else {
        rename(store, WRITE_RESOURCE, target.name()).await?;
    }
    store.sync().await?;
    if witness(store, target.name()).await? != Some(expected) {
        return Err(ConversationStorageError::MigrationIncomplete);
    }
    intent.resource = None;
    write_intent(store, intent).await?;
    Ok(())
}
