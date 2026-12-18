//! Bind recovery to the exact signed invocation and its verified broker reply.
//! Never retain the credential or accept a replacement request from the browser.
use std::sync::{Arc, Mutex};

use trogon_connector_relay::{
    AcquireCredentialRequest, AcquisitionOutcome, AcquisitionPort, BrokerAcquisitionClient, execution::HttpSendObserver,
};
use trogon_provider_gateway::llm::telemetry::{ProviderRequest, Stage, StageSpan};
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquisitionFailureReason, ReplaceRejectedAccess, acquisition_status, connector_credential_use,
};
use uuid::Uuid;

use super::super::managed_broker::GrantPins;
use super::{ConnectionGrantRef, InvocationId, Ready, RequestError};

enum Observation {
    Released(ReplaceRejectedAccess),
    Reconnect,
}

struct Pending {
    grant: ConnectionGrantRef,
    invocation: String,
    dispatch: opentelemetry::Context,
    observed: Option<Observation>,
}

// One request per route under Managed::routes. Late replies after cancellation
// must not overwrite a newer request or authorize recovery for a different call.
#[derive(Clone, Default)]
pub(super) struct Observations(Arc<Mutex<Option<Pending>>>);

impl Observations {
    // The relay runs on another task. Only join an operation to the
    // dispatch whose signed grant and invocation it actually carries.
    fn parent(&self, grant: &ConnectionGrantRef, invocation: &str) -> Option<opentelemetry::Context> {
        let pending = self.0.try_lock().ok()?;
        let call = pending.as_ref()?;
        (invocation == call.invocation && grant == &call.grant).then(|| call.dispatch.clone())
    }

    fn acquisition(&self, request: &AcquireCredentialRequest) -> Option<StageSpan> {
        let connector_credential_use::Binding::HttpProxy(binding) = request.r#use.binding.as_ref()? else {
            return None;
        };
        let parent = self.parent(binding.grant_ref.as_option()?, &request.invocation_id.value)?;
        Some(Stage::Acquire.under(&parent))
    }

    fn record(&self, request: &AcquireCredentialRequest, outcome: &AcquisitionOutcome) {
        let Some(connector_credential_use::Binding::HttpProxy(binding)) = &request.r#use.binding else {
            return;
        };
        let Ok(mut pending) = self.0.lock() else { return };
        let Some(call) = pending.as_mut() else { return };
        if request.invocation_id.value != call.invocation || binding.grant_ref.as_option() != Some(&call.grant) {
            return;
        }
        call.observed = match outcome {
            AcquisitionOutcome::Credential(credential) => Some(Observation::Released(ReplaceRejectedAccess {
                original_acquisition_ref: credential.acquisition_ref().clone().into(),
                rejected_credential_generation: credential.credential_generation(),
            })),
            AcquisitionOutcome::Failure(failure)
                if failure.reason.as_known() == Some(AcquisitionFailureReason::ReconnectRequired) =>
            {
                Some(Observation::Reconnect)
            }
            AcquisitionOutcome::Status(status)
                if matches!(&status.custody,
                Some(acquisition_status::Custody::Failed(failure))
                    if failure.reason.as_known() == Some(AcquisitionFailureReason::ReconnectRequired)) =>
            {
                Some(Observation::Reconnect)
            }
            _ => None,
        };
    }
}

impl HttpSendObserver for Observations {
    fn start(
        &self,
        grant: &ConnectionGrantRef,
        invocation: &InvocationId,
        method: &str,
    ) -> Option<Box<dyn FnOnce(Option<u16>) + Send>> {
        if !matches!(method, "GET" | "POST") {
            return None;
        }
        let parent = self.parent(grant, &invocation.value)?;
        let span = ProviderRequest::start(&parent, method);
        Some(Box::new(move |status| span.complete(status)))
    }
}

pub(super) struct ObservedBroker {
    pub client: BrokerAcquisitionClient<async_nats::Client>,
    pub pins: GrantPins,
    pub observations: Observations,
}

impl AcquisitionPort for ObservedBroker {
    type Error = <BrokerAcquisitionClient<async_nats::Client> as AcquisitionPort>::Error;

    async fn acquire(&self, mut request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        self.pins.prepare_read(&mut request);
        let stage = self.observations.acquisition(&request);
        let reply = self.client.acquire(&request).await;
        if let Some(span) = stage {
            span.complete(matches!(reply, Ok(AcquisitionOutcome::Credential(_))));
        }
        let outcome = reply?;
        self.observations.record(&request, &outcome);
        Ok(outcome)
    }
}

pub(super) enum Attempt {
    Response(reqwest::Response),
    Unauthorized(ReplaceRejectedAccess),
}

impl Ready {
    pub(super) fn observe(&self, invocation: Uuid, primary: bool) -> Result<StageSpan, ()> {
        let dispatch = Stage::Dispatch.start().invocation(invocation, primary);
        *self.relay.observations.0.lock().map_err(|_| ())? = Some(Pending {
            grant: self.reference(),
            invocation: invocation.to_string(),
            dispatch: dispatch.context(),
            observed: None,
        });
        Ok(dispatch)
    }

    pub(super) async fn finish(
        &self,
        invocation: Uuid,
        result: Result<reqwest::Response, RequestError>,
    ) -> Result<Attempt, RequestError> {
        let observation = self
            .relay
            .observations
            .0
            .lock()
            .map_err(|_| ())?
            .take()
            .filter(|call| call.invocation == invocation.to_string() && call.grant == self.reference())
            .and_then(|call| call.observed);
        if matches!(observation, Some(Observation::Reconnect)) {
            return Err(RequestError::ReconnectRequired);
        }
        // Only read() and Inference::send can return an upstream-marked response.
        let reply = result?;
        if reply.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Ok(Attempt::Response(reply));
        }
        drop(reply);
        if let Some(Observation::Released(access)) = observation
            && let Some((source, reqwest::StatusCode::UNAUTHORIZED)) =
                self.relay.terminal(&self.reference(), invocation).await
            && source == "upstream"
        {
            return Ok(Attempt::Unauthorized(access));
        }
        Err(RequestError::UpstreamUnauthorized(super::Recovery::Unavailable))
    }
}

#[cfg(test)]
#[test]
fn only_the_exact_pending_grant_and_invocation_can_join_provider_dispatch() {
    let observations = Observations::default();
    let mut grant = ConnectionGrantRef::default();
    grant.grant_id.get_or_insert_default().value = "grant".to_owned();
    grant
        .resource_parent
        .get_or_insert_default()
        .project_id
        .get_or_insert_default()
        .value = "project".to_owned();
    let invocation = InvocationId {
        value: Uuid::new_v4().to_string(),
    };
    assert!(observations.start(&grant, &invocation, "POST").is_none());
    *observations.0.lock().unwrap() = Some(Pending {
        grant: grant.clone(),
        invocation: invocation.value.clone(),
        dispatch: opentelemetry::Context::new(),
        observed: None,
    });
    let stale = InvocationId {
        value: Uuid::new_v4().to_string(),
    };
    let mut foreign = grant.clone();
    foreign
        .resource_parent
        .get_or_insert_default()
        .project_id
        .get_or_insert_default()
        .value = "other".to_owned();
    assert!(observations.start(&foreign, &invocation, "POST").is_none());
    assert!(observations.start(&grant, &stale, "POST").is_none());
    assert!(observations.start(&grant, &invocation, "unknown").is_none());
    let finish = observations.start(&grant, &invocation, "POST").unwrap();
    *observations.0.lock().unwrap() = None;
    finish(Some(200));
    assert!(observations.start(&grant, &invocation, "POST").is_none());
}
