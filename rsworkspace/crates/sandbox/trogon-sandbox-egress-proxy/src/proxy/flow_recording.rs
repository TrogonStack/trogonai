//! Where a [`TlsInterceptContext`] records the flows it lets through: as
//! published records, in the lease's activity log, or both.

use std::sync::Arc;

use trogon_sandbox_contract::EgressCarriage;

use super::TlsInterceptContext;
use crate::activity_log::{ActivityLog, NotedDenials};
use crate::egress_record::{AllowedDestination, EgressRecorder, FlowRecords};
use crate::request_filter::DeniedRequestObserver;

impl TlsInterceptContext {
    /// Records each connection and each read request it lets through; see
    /// [`EgressRecorder`].
    pub fn with_records(mut self, records: Arc<EgressRecorder>) -> Self {
        self.records = Some(records);
        self
    }

    /// Records a connection to `destination` carried as `carried`, and says
    /// where the requests read on it are recorded.
    pub(crate) async fn record_connection(
        &self,
        destination: AllowedDestination,
        carried: EgressCarriage,
    ) -> Option<FlowRecords> {
        let records = self.flow_records(destination, carried)?;
        records.connection().await;
        Some(records)
    }

    /// Where the requests read on a connection to `destination` are recorded,
    /// with no record of the connection itself.
    pub(crate) fn flow_records(&self, destination: AllowedDestination, carried: EgressCarriage) -> Option<FlowRecords> {
        FlowRecords::new(self.records.clone(), self.activity.clone(), destination, carried)
    }

    /// Notes each connection, request, refusal and byte count in `activity`,
    /// for a decider to be shown; see [`ActivityLog`].
    pub fn with_activity(mut self, activity: Arc<ActivityLog>) -> Self {
        self.activity = Some(activity);
        self
    }

    /// Where a connection's denied requests go: noted in the activity log,
    /// when there is one, and passed to the request-denial observer.
    pub(crate) fn denied_requests(&self) -> Option<Arc<dyn DeniedRequestObserver>> {
        match &self.activity {
            Some(activity) => Some(Arc::new(NotedDenials {
                activity: Arc::clone(activity),
                then: self.request_denials.clone(),
            })),
            None => self.request_denials.clone(),
        }
    }

    /// Notes a connection or request to `host:port` the proxy refused.
    pub(crate) fn note_denied(&self, host: &str, port: u16) {
        if let Some(activity) = &self.activity {
            activity.denied(host, port);
        }
    }
}
