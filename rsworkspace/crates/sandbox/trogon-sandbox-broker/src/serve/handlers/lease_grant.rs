use std::sync::Arc;

use trogon_sandbox_contract::{LeaseError, LeaseForkRequest, LeaseRequest, LeaseResponse, TenantId};

use crate::serve::route_context::RouteContext;

/// Remembers the tenant of a granted lease, so later evidence about the lease can be attributed. A
/// lease still launching is remembered too: its launch finishes in the background, and evidence
/// from it can arrive before the caller's repeat is granted.
async fn remember_grant(context: &RouteContext, tenant: TenantId, response: &LeaseResponse) {
    let lease_id = match response {
        LeaseResponse::Granted(granted) => &granted.lease_id,
        LeaseResponse::Denied(LeaseError::LeaseLaunching { lease_id, .. }) => lease_id,
        LeaseResponse::Denied(_) => return,
    };
    context.lease_tenants.write().await.insert(lease_id.clone(), tenant);
}

pub(crate) async fn lease(context: Arc<RouteContext>, request: LeaseRequest) -> LeaseResponse {
    let tenant = request.tenant.clone();
    let response = context.broker.handle_repeatable_lease_request(request).await;
    remember_grant(&context, tenant, &response).await;
    response
}

pub(crate) async fn fork(context: Arc<RouteContext>, request: LeaseForkRequest) -> LeaseResponse {
    let tenant = request.tenant.clone();
    let response = context.broker.handle_fork_request(request).await;
    remember_grant(&context, tenant, &response).await;
    response
}
