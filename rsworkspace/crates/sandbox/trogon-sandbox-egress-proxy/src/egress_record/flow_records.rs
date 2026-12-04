use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use trogon_sandbox_contract::{EgressCarriage, EgressCredential, EgressRecord, RecordedRequest, SecretName};

use super::{AllowedDestination, EgressRecorder};
use crate::activity_log::ActivityLog;
use crate::proxy_outcome::ProxyOutcome;

/// Where the connection to one allowed destination, and the requests read on
/// it, are recorded: published as records, noted in the lease's activity, or
/// both.
#[derive(Clone)]
pub(crate) struct FlowRecords {
    recorder: Option<Arc<EgressRecorder>>,
    activity: Option<Arc<ActivityLog>>,
    destination: AllowedDestination,
    carried: EgressCarriage,
}

impl FlowRecords {
    /// `None` when there is nowhere to record the flow.
    pub(crate) fn new(
        recorder: Option<Arc<EgressRecorder>>,
        activity: Option<Arc<ActivityLog>>,
        destination: AllowedDestination,
        carried: EgressCarriage,
    ) -> Option<Self> {
        (recorder.is_some() || activity.is_some()).then_some(Self {
            recorder,
            activity,
            destination,
            carried,
        })
    }

    /// Records the allowed connection itself.
    pub(crate) async fn connection(&self) {
        if let Some((activity, host)) = self.noted() {
            activity.connected(&host, self.destination.port);
        }
        if let Some(recorder) = &self.recorder {
            recorder.publish(self.record(recorder)).await;
        }
    }

    /// Notes what a finished connection recorded in `records` sent upstream,
    /// and hands its outcome back.
    pub(crate) fn finish(records: Option<&Self>, outcome: ProxyOutcome) -> ProxyOutcome {
        if let (
            Some(records),
            ProxyOutcome::Completed {
                bytes_client_to_upstream,
                ..
            },
        ) = (records, &outcome)
        {
            records.sent(*bytes_client_to_upstream);
        }
        outcome
    }

    /// Notes `bytes` sent upstream.
    pub(crate) fn sent(&self, bytes: u64) {
        if let Some((activity, host)) = self.noted() {
            activity.sent(&host, self.destination.port, bytes);
        }
    }

    /// Records one request sent upstream: the bindings substituted in its head
    /// and held body, those substituted in its body as it streamed, and the
    /// credential a rule added.
    pub(crate) async fn request(
        &self,
        method: &str,
        target: &str,
        head: &BTreeSet<SecretName>,
        streamed: Option<&BTreeSet<SecretName>>,
        credential: Option<EgressCredential>,
    ) {
        let bindings: BTreeSet<&SecretName> = head.iter().chain(streamed.into_iter().flatten()).collect();
        if let Some((activity, host)) = self.noted() {
            activity.requested(&host, self.destination.port, bindings.iter().copied());
        }
        let Some(recorder) = &self.recorder else {
            return;
        };
        let record = EgressRecord {
            request: Some(RecordedRequest::new(method, target)),
            bindings: bindings.into_iter().cloned().collect(),
            credential,
            ..self.record(recorder)
        };
        recorder.publish(record).await;
    }

    /// The activity log and the name the destination is noted under: the
    /// host the lease used, or the address when it used none.
    fn noted(&self) -> Option<(&ActivityLog, String)> {
        let activity = self.activity.as_deref()?;
        let destination = &self.destination;
        let host = match (&destination.host, destination.dest_ip) {
            (Some(host), _) => host.clone(),
            (None, Some(ip)) => ip.to_string(),
            (None, None) => return None,
        };
        Some((activity, host))
    }

    /// The record of the connection, with no request.
    fn record(&self, recorder: &EgressRecorder) -> EgressRecord {
        let destination = &self.destination;
        EgressRecord {
            lease_id: recorder.lease_id().clone(),
            host: destination.host.clone(),
            port: destination.port,
            dest_ip: destination.dest_ip,
            allowed_by: destination.allowed_by.clone(),
            carried: self.carried,
            request: None,
            bindings: Vec::new(),
            credential: None,
            dropped_before: 0,
            at: SystemTime::now(),
        }
    }
}

impl fmt::Debug for FlowRecords {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FlowRecords")
            .field("destination", &self.destination)
            .field("carried", &self.carried)
            .finish()
    }
}
