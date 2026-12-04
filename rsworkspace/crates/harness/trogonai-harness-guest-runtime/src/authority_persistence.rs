//! Read-only guest adapter over a host-issued canonical authority resource.

use crate::bindings::trogonstack::trogonai::authority_reads::{self as wit, AuthorityReader};
use trogonai_harness_subagent::authority::{
    ResolveError,
    persistence::{AuthorityPersistence, DurableAuthority},
};
use trogonai_harness_subagent::{communication_store, control_store};
use trogonai_harness_types::SessionId;

/// Authority persistence scoped by the host to an existing session tree.
pub struct WasmAuthorityPersistence {
    reader: AuthorityReader,
}
impl WasmAuthorityPersistence {
    /// Request reads for an existing parent in the embedding's scope.
    pub async fn open(parent: &SessionId) -> Result<Self, ResolveError> {
        Ok(Self {
            reader: wit::open(parent.as_str().to_owned()).await.map_err(map_error)?,
        })
    }
}
fn map_error(error: wit::ReadError) -> ResolveError {
    match error {
        wit::ReadError::InvalidRecord => ResolveError::InvalidControlRecord,
        wit::ReadError::Unauthorized => ResolveError::HostAuthorityUnavailable,
        wit::ReadError::Unavailable => ResolveError::StoreUnavailable,
    }
}
#[async_trait::async_trait(?Send)]
impl AuthorityPersistence for WasmAuthorityPersistence {
    async fn load_control(&self, id: &SessionId) -> Result<Option<control_store::Record>, ResolveError> {
        self.reader
            .control(id.as_str().to_owned())
            .await
            .map_err(map_error)?
            .map(|record| {
                if record.session_id != id.as_str() {
                    return Err(ResolveError::InvalidControlRecord);
                }
                control_store::decode_transport(&record.value, id).map_err(|_| ResolveError::InvalidControlRecord)
            })
            .transpose()
    }
    async fn load_authority(&self, id: &SessionId) -> Result<DurableAuthority, ResolveError> {
        let record = self.reader.authority(id.as_str().to_owned()).await.map_err(map_error)?;
        match record {
            Some(record) => {
                if record.session_id != id.as_str() {
                    return Err(ResolveError::InvalidControlRecord);
                }
                let ledger = communication_store::decode_transport(&record.value, id)
                    .map_err(|_| ResolveError::InvalidControlRecord)?;
                Ok(DurableAuthority {
                    grants: ledger.authority_grants().clone(),
                    generation: ledger.authority_generation(),
                })
            }
            None => Ok(DurableAuthority {
                grants: trogonai_harness_permissions::SessionGrants::new(),
                generation: 0,
            }),
        }
    }
}
