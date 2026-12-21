use crate::value::{
    AadLayout, EventType, KvKey, KvStoreName, LengthPrefixError, LengthPrefixed, MessageFullName, NatsMessageId,
    ObjectName, ObjectStoreName, SeriesId, StoredSubject, StreamName, TenantId,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealingContext {
    tenant: TenantId,
    store: crate::value::StoreName,
    fields: Fields,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Fields {
    StreamEvent {
        subject: StoredSubject,
        msg_id: NatsMessageId,
        event_type: EventType,
    },
    KvRecord {
        key: KvKey,
        message: MessageFullName,
    },
    ClaimBlob {
        object: ObjectName,
    },
    Object {
        object: ObjectName,
        message: MessageFullName,
    },
}

impl SealingContext {
    pub fn stream_event(
        tenant: TenantId,
        stream: StreamName,
        subject: StoredSubject,
        msg_id: NatsMessageId,
        event_type: EventType,
    ) -> Self {
        Self {
            tenant,
            store: stream.into(),
            fields: Fields::StreamEvent {
                subject,
                msg_id,
                event_type,
            },
        }
    }

    pub fn kv_record(tenant: TenantId, store: KvStoreName, key: KvKey, message: MessageFullName) -> Self {
        Self {
            tenant,
            store: store.into(),
            fields: Fields::KvRecord { key, message },
        }
    }

    pub fn claim_blob(tenant: TenantId, store: ObjectStoreName, object: ObjectName) -> Self {
        Self {
            tenant,
            store: store.into(),
            fields: Fields::ClaimBlob { object },
        }
    }

    pub fn object(tenant: TenantId, store: ObjectStoreName, object: ObjectName, message: MessageFullName) -> Self {
        Self {
            tenant,
            store: store.into(),
            fields: Fields::Object { object, message },
        }
    }

    pub fn layout(&self) -> AadLayout {
        match self.fields {
            Fields::StreamEvent { .. } => AadLayout::StreamEvent,
            Fields::KvRecord { .. } => AadLayout::KvRecord,
            Fields::ClaimBlob { .. } => AadLayout::ClaimBlob,
            Fields::Object { .. } => AadLayout::Object,
        }
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn series_id(&self) -> SeriesId {
        SeriesId::new(self.tenant.clone(), self.store.clone())
    }

    pub fn aad(&self) -> Result<Vec<u8>, LengthPrefixError> {
        let mut aad = LengthPrefixed::new();
        aad.push(self.layout().label().as_bytes())?
            .push(self.tenant.as_str().as_bytes())?
            .push(self.store.to_string().as_bytes())?;
        match &self.fields {
            Fields::StreamEvent {
                subject,
                msg_id,
                event_type,
            } => {
                aad.push(subject.as_str().as_bytes())?
                    .push(msg_id.as_str().as_bytes())?
                    .push(event_type.as_str().as_bytes())?;
            }
            Fields::KvRecord { key, message } => {
                aad.push(key.as_str().as_bytes())?.push(message.as_str().as_bytes())?;
            }
            Fields::ClaimBlob { object } => {
                aad.push(object.as_str().as_bytes())?;
            }
            Fields::Object { object, message } => {
                aad.push(object.as_str().as_bytes())?
                    .push(message.as_str().as_bytes())?;
            }
        }
        Ok(aad.into_bytes())
    }
}
