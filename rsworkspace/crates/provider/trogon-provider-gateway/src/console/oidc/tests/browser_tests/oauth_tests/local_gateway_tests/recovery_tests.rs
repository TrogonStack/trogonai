//! Bind recovery to the exact signed invocation and its verified broker reply.
//! Never retain the credential or accept a replacement request from the browser.
use trogon_provider_gateway::llm::telemetry::{Stage, StageSpan};
use trogonai_credential_broker_proto::v1alpha1::ReplaceRejectedAccess;
use uuid::Uuid;

use super::observation_tests::{Observation, Pending};
use super::{Ready, RequestError};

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
