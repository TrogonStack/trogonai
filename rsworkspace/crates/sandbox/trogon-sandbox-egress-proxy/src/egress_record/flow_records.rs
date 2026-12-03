use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use trogon_sandbox_contract::{EgressCarriage, EgressCredential, EgressRecord, RecordedRequest, SecretName};

use super::{AllowedDestination, EgressRecorder};

/// Where the connection to one allowed destination, and the requests read on
/// it, are recorded.
#[derive(Clone)]
pub(crate) struct FlowRecords {
    recorder: Arc<EgressRecorder>,
    destination: AllowedDestination,
    carried: EgressCarriage,
}

impl FlowRecords {
    pub(crate) fn new(recorder: Arc<EgressRecorder>, destination: AllowedDestination, carried: EgressCarriage) -> Self {
        Self {
            recorder,
            destination,
            carried,
        }
    }

    /// Records the allowed connection itself.
    pub(crate) async fn connection(&self) {
        self.recorder.publish(self.record()).await;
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
        let record = EgressRecord {
            request: Some(RecordedRequest::new(method, target)),
            bindings: bindings.into_iter().cloned().collect(),
            credential,
            ..self.record()
        };
        self.recorder.publish(record).await;
    }

    /// The record of the connection, with no request.
    fn record(&self) -> EgressRecord {
        let destination = &self.destination;
        EgressRecord {
            lease_id: self.recorder.lease_id().clone(),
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
