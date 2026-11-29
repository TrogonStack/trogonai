use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use rusqlite::{Connection, OptionalExtension, params};
use trogon_sandbox_contract::{DispatchTarget, LeaseId, ProviderKind, TenantId, WorkerId};
use trogon_sandbox_protocol::AttemptLedger;
use trogon_sandbox_providers::{ConfirmedK8sLease, K8sReceiptRecorder, K8sResourceKind, K8sResourceReceipt};
use uuid::Uuid;

use crate::K8sDispatchError;

/// Kubernetes custody tables in the replica's single-owner attempt database. A rollback
/// adds a new allocation under the same assignment. Receipts survive until cleanup succeeds.
pub(crate) struct K8sDispatchStore {
    pub(crate) ledger: Arc<AttemptLedger>,
    database: Mutex<Connection>,
    namespace: String,
}

pub(crate) struct Allocation {
    id: Uuid,
    store: Arc<K8sDispatchStore>,
}

impl Allocation {
    fn candidate(&self, key: &str) -> Result<(), rusqlite::Error> {
        self.store.db().execute(
            "UPDATE k8s_allocations SET candidate=?2 WHERE id=?1",
            params![self.id.to_string(), key],
        )?;
        Ok(())
    }
}

impl K8sReceiptRecorder for Allocation {
    fn allocation_id(&self) -> Uuid {
        self.id
    }

    fn creating_job(&self, name: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.candidate(name)?)
    }

    fn claiming(&self, pod: &K8sResourceReceipt) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.candidate(&pod.authority_key())?)
    }

    fn record(&self, receipt: &K8sResourceReceipt) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.store.record(self.id, receipt)?;
        Ok(())
    }
}

impl K8sDispatchStore {
    pub(crate) fn open(path: &Path, worker: WorkerId, namespace: &str) -> Result<Self, K8sDispatchError> {
        let ledger = Arc::new(AttemptLedger::open_for_adoption(
            path,
            ProviderKind::K8sMicroVm,
            Some(worker),
        )?);
        let mut database = Connection::open(path)?;
        database.pragma_update(None, "synchronous", "FULL")?;
        database.pragma_update(None, "foreign_keys", "ON")?;
        database.busy_timeout(crate::constants::DISPATCH_STORE_BUSY_TIMEOUT)?;
        let tx = database.transaction()?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS k8s_namespace (id INTEGER PRIMARY KEY CHECK(id=1), namespace TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS k8s_assignments (lease TEXT PRIMARY KEY, tenant TEXT NOT NULL, target TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS k8s_allocations (id TEXT PRIMARY KEY, lease TEXT NOT NULL REFERENCES k8s_assignments ON DELETE CASCADE, owner TEXT, candidate TEXT);
            CREATE INDEX IF NOT EXISTS k8s_by_lease ON k8s_allocations(lease);
            CREATE TABLE IF NOT EXISTS k8s_receipts (allocation TEXT NOT NULL REFERENCES k8s_allocations ON DELETE CASCADE,
                kind TEXT NOT NULL, name TEXT NOT NULL, uid TEXT NOT NULL, PRIMARY KEY(allocation,kind,name,uid));")?;
        tx.execute("INSERT OR IGNORE INTO k8s_namespace VALUES (1,?1)", [namespace])?;
        let bound: String = tx.query_row("SELECT namespace FROM k8s_namespace WHERE id=1", [], |row| row.get(0))?;
        if bound != namespace {
            return Err(K8sDispatchError::Namespace);
        }
        tx.commit()?;
        Ok(Self {
            ledger,
            database: Mutex::new(database),
            namespace: namespace.to_owned(),
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn assignment(&self, lease: &LeaseId) -> Result<Option<(TenantId, DispatchTarget)>, K8sDispatchError> {
        let row = self
            .db()
            .query_row(
                "SELECT tenant,target FROM k8s_assignments WHERE lease=?1",
                [lease.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        row.map(|(tenant, target)| Ok((TenantId::new(tenant)?, serde_json::from_str(&target)?)))
            .transpose()
    }

    pub(crate) fn leases(&self) -> Result<Vec<LeaseId>, K8sDispatchError> {
        let db = self.db();
        let mut query = db.prepare("SELECT lease FROM k8s_assignments")?;
        Ok(query
            .query_map([], |row| Ok(LeaseId::new(row.get::<_, String>(0)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Persist the intent before a Job create or a warm Pod claim can reach the API.
    pub(crate) fn begin(
        self: &Arc<Self>,
        lease: &LeaseId,
        tenant: &TenantId,
        target: &DispatchTarget,
    ) -> Result<Arc<Allocation>, K8sDispatchError> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let tenant = tenant.as_str();
        let target = serde_json::to_string(target)?;
        tx.execute(
            "INSERT OR IGNORE INTO k8s_assignments VALUES (?1,?2,?3)",
            params![lease.as_str(), tenant, target],
        )?;
        let id = Uuid::new_v4();
        let inserted = tx.execute(
            "INSERT INTO k8s_allocations(id,lease) SELECT ?1,lease FROM k8s_assignments
            WHERE lease=?2 AND tenant=?3 AND target=?4",
            params![id.to_string(), lease.as_str(), tenant, target],
        )?;
        if inserted != 1 {
            return Err(K8sDispatchError::Foreign);
        }
        tx.commit()?;
        Ok(Arc::new(Allocation {
            id,
            store: self.clone(),
        }))
    }

    fn record(&self, id: Uuid, receipt: &K8sResourceReceipt) -> Result<(), K8sDispatchError> {
        if receipt.namespace() != self.namespace {
            return Err(K8sDispatchError::Namespace);
        }
        let mut db = self.db();
        let tx = db.transaction()?;
        let id = id.to_string();
        // The first confirmed resource is the suspended Job or the exclusively claimed warm Pod.
        if matches!(receipt.kind(), K8sResourceKind::Job | K8sResourceKind::Pod) {
            tx.execute(
                "UPDATE k8s_allocations SET owner=?2 WHERE id=?1 AND owner IS NULL",
                params![id, receipt.authority_key()],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO k8s_receipts VALUES (?1,?2,?3,?4)",
            params![
                id,
                serde_json::to_string(&receipt.kind())?,
                receipt.name(),
                receipt.uid()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// If the create response was lost, the random allocation label ties the first observed
    /// owner to the precommitted intent. Once pinned, even copying every label cannot transfer custody.
    pub(crate) fn observe(&self, found: &mut ConfirmedK8sLease) -> Result<bool, K8sDispatchError> {
        let Some(token) = &found.allocation else {
            return Ok(self.assignment(&LeaseId::new(&found.lease_id))?.is_none());
        };
        let Some(tenant) = &found.tenant else {
            return Ok(false);
        };
        let row = self
            .db()
            .query_row(
                "SELECT a.owner,a.candidate FROM k8s_allocations a JOIN k8s_assignments s ON s.lease=a.lease
            WHERE a.id=?1 AND s.lease=?2 AND s.tenant=?3",
                params![token, found.lease_id, tenant],
                |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        let Some((owner, candidate)) = row else {
            return Ok(false);
        };
        let key = found.owner.authority_key();
        let confirmed = match owner {
            Some(owner) => owner == key,
            None if found.owner.kind() == K8sResourceKind::Pod => candidate.as_deref() == Some(&key),
            None => found.awaiting_uid_record && candidate.as_deref() == Some(found.owner.name()),
        };
        if !confirmed {
            return Ok(false);
        }
        let id = Uuid::parse_str(token)?;
        let known = self.read_receipts(None, Some(token))?;
        // A new incarnation at a known name needs a fresh write receipt from this worker.
        found.resources.retain(|resource| {
            !known
                .iter()
                .any(|old| old.kind() == resource.kind() && old.name() == resource.name())
                || known.contains(resource)
        });
        found.pod = found.pod.take().filter(|pod| found.resources.contains(pod));
        for resource in found.resources.iter().filter(|r| !known.contains(r)) {
            self.record(id, resource)?;
        }
        Ok(true)
    }

    /// A policy or rollback Secret may be replaced after the launch recorder has gone out of scope.
    pub(crate) fn record_dependent(
        &self,
        owner: &K8sResourceReceipt,
        receipt: &K8sResourceReceipt,
    ) -> Result<(), K8sDispatchError> {
        let id = self
            .db()
            .query_row(
                "SELECT id FROM k8s_allocations WHERE owner=?1",
                [owner.authority_key()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(id) = id {
            self.record(Uuid::parse_str(&id)?, receipt)?;
        }
        Ok(())
    }

    pub(crate) fn receipts(&self, lease: &LeaseId) -> Result<Vec<K8sResourceReceipt>, K8sDispatchError> {
        self.read_receipts(Some(lease.as_str()), None)
    }

    fn read_receipts(
        &self,
        lease: Option<&str>,
        allocation: Option<&str>,
    ) -> Result<Vec<K8sResourceReceipt>, K8sDispatchError> {
        let db = self.db();
        let mut query = db.prepare("SELECT r.kind,r.name,r.uid FROM k8s_receipts r JOIN k8s_allocations a ON a.id=r.allocation WHERE a.lease=?1 OR a.id=?2 ORDER BY r.rowid")?;
        let rows = query.query_map(params![lease, allocation], |row| {
            Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
        })?;
        rows.map(|row| {
            let (kind, name, uid) = row?;
            let metadata = ObjectMeta {
                namespace: Some(self.namespace.clone()),
                name: Some(name),
                uid: Some(uid),
                ..Default::default()
            };
            Ok(K8sResourceReceipt::from_metadata(
                serde_json::from_str(&kind)?,
                &self.namespace,
                &metadata,
            )?)
        })
        .collect()
    }

    pub(crate) fn forget(&self, lease: &LeaseId) -> Result<(), K8sDispatchError> {
        self.db()
            .execute("DELETE FROM k8s_assignments WHERE lease=?1", [lease.as_str()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
