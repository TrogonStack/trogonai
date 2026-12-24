use std::time::Duration;

use anyhow::{Context, Result, ensure};
use prost::Message;
use tokio::time::timeout;
use trogon_sandbox_client::ClientError;
use trogon_sandbox_contract::{LeaseError, LeaseGranted, OperationId, OperationKind, OperationResult, OperationState};

use super::Run;
use crate::{
    now,
    report::{Provider, ReportView, State, digest},
    wire::BindReportLease,
};

pub(super) struct Allocation {
    pub(super) grant: LeaseGranted,
    pub(super) binding: BindReportLease,
}

impl Run<'_> {
    pub(super) async fn allocation(&self, view: &ReportView, create: bool) -> Result<Option<Allocation>> {
        let request = self.lease_request(view)?;
        let id = OperationId::new(&view.operation_id)?;
        if create && now()? < view.spec()?.deadline {
            // Even a lost reply is reconciled against the original operation. Never allocate a substitute.
            let _response = self
                .client
                .lease_with_operation(&request, Some(id.clone()), Duration::from_secs(90))
                .await;
        }
        let Ok(record) = self.client.get_operation(request.tenant.clone(), &id).await else {
            return Ok(None);
        };
        let fingerprint = digest(&serde_json::to_vec(&(
            &request.tenant,
            OperationKind::Create,
            &request,
        ))?);
        ensure!(
            record.id == id
                && record.tenant == request.tenant
                && record.kind == OperationKind::Create
                && record.request_fingerprint == fingerprint,
            "broker request identity mismatch"
        );
        if record.state != OperationState::Succeeded || record.cancellation.is_some() || record.compensation.is_some() {
            return Ok(None);
        }
        let Some(OperationResult::Granted(grant)) = record.result.as_ref() else {
            return Ok(None);
        };
        let allocation = record.allocation.as_ref().context("missing broker allocation")?;
        // A queue-dispatched worker has no named target. The broker durably binds the
        // quota reservation to the original dispatch attempt on both paths.
        let attempt = &allocation.reservation.attempt_id;
        ensure!(
            record.target.as_ref() == Some(&grant.lease_id)
                && allocation.reservation.tenant == request.tenant
                && allocation
                    .target
                    .as_ref()
                    .is_none_or(|target| &target.attempt_id == attempt)
                && allocation.lease_id == grant.lease_id
                && allocation.provider == grant.provider
                && allocation.sandbox_id.as_str() == grant.sandbox_id
                && grant.provider == self.request.provider.kind()
                && grant.operation_id.as_ref().is_none_or(|op| *op == id)
                && grant.evidence_subject == format!("sandbox.evidence.{}.>", grant.lease_id.as_str())
                && grant.lease_id.as_str().bytes().all(|b| b.is_ascii_alphanumeric())
                && !grant.lease_id.as_str().is_empty(),
            "wrong broker allocation"
        );
        let binding = BindReportLease {
            operation_id: view.operation_id.clone(),
            // The raw broker lease and attempt stay in its private ledger.
            lease_id: digest(grant.lease_id.as_str().as_bytes()),
            worker_attempt: digest(attempt.as_str().as_bytes()),
            correlation_id: view.operation_id.clone(),
            broker_receipt_ref: digest(&serde_json::to_vec(&record)?),
            spec_digest: digest(&view.spec()?.encode_to_vec()),
            provider: self.request.provider.name().into(),
            allocated: true,
            compensated: false,
            isolation_verified: false,
            idle: self.request.provider == Provider::Kubernetes,
        };
        Ok(Some(Allocation {
            grant: grant.clone(),
            binding,
        }))
    }

    pub(super) async fn cleanup(&self, view: &ReportView, grant: &LeaseGranted) -> Result<Option<String>> {
        if self.request.provider == Provider::WasmCloud {
            // The worker emits Completed only after successful reclaim. Failed alone is insufficient.
            return Ok(if view.state == State::Completed {
                Some(
                    timeout(Duration::from_secs(5), self.wasm_completion(grant, &view.input_digest))
                        .await??
                        .receipt,
                )
            } else {
                None
            });
        }
        let id = OperationId::new(digest(format!("delete/{}", view.operation_id).as_bytes()))?;
        let tenant = self.lease_request(view)?.tenant;
        let record = match self.client.get_operation(tenant.clone(), &id).await {
            Ok(record) => record,
            Err(ClientError::Denied(LeaseError::OperationNotFound { operation_id })) if operation_id == id => {
                let _response = self
                    .client
                    .delete_lease_with_operation(tenant.clone(), &grant.lease_id, Some(id.clone()))
                    .await;
                let Ok(record) = self.client.get_operation(tenant.clone(), &id).await else {
                    return Ok(None);
                };
                record
            }
            Err(_) => return Ok(None),
        };
        ensure!(
            record.id == id
                && record.tenant == tenant
                && record.target.as_ref() == Some(&grant.lease_id)
                && record.kind == OperationKind::Delete,
            "broker cleanup identity mismatch"
        );
        if !record.state.is_terminal() {
            return Ok(None);
        }
        ensure!(
            record.state == OperationState::Succeeded && matches!(record.result, Some(OperationResult::Deleted)),
            "report cleanup unresolved: broker delete ended without a deletion receipt"
        );
        Ok(Some(digest(&serde_json::to_vec(&record)?)))
    }
}
