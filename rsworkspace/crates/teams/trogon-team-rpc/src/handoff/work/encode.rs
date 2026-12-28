use buffa::Message;
use trogon_team::WorkPhase;
use trogon_team_nats::WorkView;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

pub(super) fn encode_response(method: &str, view: &WorkView, context: &super::Context) -> Result<Vec<u8>, Error> {
    let mut work = encode_view(view)?;
    if let Some(agent) = context.agent_eligibility() {
        work.acting_agent_id = Some(agent.caller.as_str().to_owned());
    }
    Ok(match method {
        "OfferPrivateWork" => wire::OfferPrivateWorkResponse { work: work.into() }.encode_to_vec(),
        "OfferWork" => wire::OfferWorkResponse { work: work.into() }.encode_to_vec(),
        "ClaimWork" => wire::ClaimWorkResponse { work: work.into() }.encode_to_vec(),
        "ClaimPrivateWork" => wire::ClaimPrivateWorkResponse { work: work.into() }.encode_to_vec(),
        "RenewWork" => wire::RenewWorkResponse { work: work.into() }.encode_to_vec(),
        "CompleteWork" => wire::CompleteWorkResponse { work: work.into() }.encode_to_vec(),
        "CancelWork" => wire::CancelWorkResponse { work: work.into() }.encode_to_vec(),
        "GetWork" => wire::GetWorkResponse { work: work.into() }.encode_to_vec(),
        _ => return Err(Error::NotFound),
    })
}

fn encode_view(view: &WorkView) -> Result<wire::WorkView, Error> {
    let scope = view.snapshot.scope.as_ref().ok_or(Error::InvalidHistory)?;
    let mut encoded = wire::WorkView {
        task_id: Some(scope.task_id.as_str().to_owned()),
        revision: view.snapshot.revision,
        private_recipient_agent_id: view
            .snapshot
            .private_recipient
            .as_ref()
            .map(|r| r.caller().as_str().to_owned()),
        ..Default::default()
    };

    match &view.snapshot.phase {
        WorkPhase::Missing => return Err(Error::NotFound),
        WorkPhase::Offered {
            offer_id,
            role,
            correlation,
            evidence,
            required_capabilities,
            budget,
        } => {
            encoded.status = Some("offered".into());
            encoded.offer_id = Some(offer_id.as_str().to_owned());
            encoded.role_id = Some(role.as_str().to_owned());
            encoded.correlation_id = Some(correlation.as_str().to_owned());
            encoded.evidence_ref = Some(evidence.as_str().to_owned());
            encoded.required_capabilities = required_capabilities
                .iter()
                .map(|capability| capability.as_str().to_owned())
                .collect();
            encoded.offer_budget = Some(budget.get());
        }
        WorkPhase::Claimed {
            offer_id,
            role,
            correlation,
            evidence,
            required_capabilities,
            offer_budget,
            fencing_token,
            caller,
            budget,
            expires_at,
            ..
        } => {
            encoded.status = Some("claimed".into());
            encoded.offer_id = Some(offer_id.as_str().to_owned());
            encoded.role_id = Some(role.as_str().to_owned());
            encoded.correlation_id = Some(correlation.as_str().to_owned());
            encoded.evidence_ref = Some(evidence.as_str().to_owned());
            encoded.required_capabilities = required_capabilities
                .iter()
                .map(|capability| capability.as_str().to_owned())
                .collect();
            encoded.offer_budget = Some(offer_budget.get());
            encoded.fencing_token = Some(fencing_token.get());
            encoded.holder_id = Some(caller.as_str().to_owned());
            encoded.claim_budget = Some(budget.get());
            encoded.claim_expires_at_ms = Some(expires_at.get());
        }
        WorkPhase::Completed {
            offer_id,
            role,
            offer_correlation,
            offer_evidence,
            required_capabilities,
            offer_budget,
            fencing_token,
            caller,
            result_id,
            correlation,
            evidence,
            ..
        } => {
            encoded.status = Some("completed".into());
            encoded.offer_id = Some(offer_id.as_str().to_owned());
            encoded.role_id = Some(role.as_str().to_owned());
            encoded.correlation_id = Some(offer_correlation.as_str().to_owned());
            encoded.evidence_ref = Some(offer_evidence.as_str().to_owned());
            encoded.required_capabilities = required_capabilities
                .iter()
                .map(|capability| capability.as_str().to_owned())
                .collect();
            encoded.offer_budget = Some(offer_budget.get());
            encoded.fencing_token = Some(fencing_token.get());
            encoded.holder_id = Some(caller.as_str().to_owned());
            encoded.result_id = Some(result_id.as_str().to_owned());
            encoded.result_correlation_id = Some(correlation.as_str().to_owned());
            encoded.result_evidence_ref = Some(evidence.as_str().to_owned());
        }
        WorkPhase::Cancelled {
            offer_id,
            role,
            fencing_token,
            caller,
            ..
        } => {
            encoded.status = Some("cancelled".into());
            encoded.offer_id = Some(offer_id.as_str().to_owned());
            encoded.role_id = Some(role.as_str().to_owned());
            encoded.fencing_token = fencing_token.map(|token| token.get());
            encoded.holder_id = caller.as_ref().map(|id| id.as_str().to_owned());
        }
    }

    Ok(encoded)
}
