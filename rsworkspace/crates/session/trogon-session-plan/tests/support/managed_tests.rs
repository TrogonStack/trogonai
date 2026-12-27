use serde_json::json;
use trogon_session_plan::{ManagedPlanAdmission, ManagedPlanSourceLease, ManagedReadyPlanIdentity};
use trogon_session_store::{ReadyPlanAdmission, ReadyPlanAuthority};
use trogonai_proto::session_contracts::trogonai::model_access::provider_connections::v1alpha1::ProviderProtocol;

use super::*;

const REVIEWED: [(ProviderProtocol, &str); 6] = [
    (ProviderProtocol::OpenaiResponses, "openai"),
    (ProviderProtocol::OpenaiChatCompletions, "openai"),
    (ProviderProtocol::AnthropicMessages, "anthropic"),
    (ProviderProtocol::GeminiGenerateContent, "google-gemini"),
    (ProviderProtocol::BedrockConverse, "bedrock"),
    (ProviderProtocol::BedrockModelInvoke, "bedrock"),
];

fn primary() -> plan::ResolvedModel {
    primary_for(ProviderProtocol::OpenaiResponses)
}

fn primary_for(protocol: ProviderProtocol) -> plan::ResolvedModel {
    let pin = json!({
        "versionRef":{"modelId":"catalog-model", "version":"1"},
        "definitionDigest":support::digest(b"model")
    });
    let mut selection = pin.clone();
    selection["parameters"] = json!({
        "contract":{"messageType":"google.protobuf.Empty", "version":"1", "definitionDigest":support::digest(b"params")},
        "configurationBytes":"", "configurationDigest":support::digest(b"")
    });
    let selection: agent::ModelSelection = serde_json::from_value(selection).unwrap();
    serde_json::from_value(json!({
        "selection":selection,
        "route":{
            "contractVersion":1,
            "contract":{"messageType":plan::ResolvedModelRoute::FULL_NAME, "version":"1", "definitionDigest":support::digest(b"route")},
            "modelSelectionDigest":support::digest(&selection.encode_to_vec()),
            "providerModel":{"value":"gpt-4.1-2025-04-14"},
            "protocol":protocol,
            "driver":{
                "driverId":"responses", "version":"1", "definitionDigest":support::digest(b"driver"),
                "translationContract":{"messageType":"example.Translation", "version":"1", "definitionDigest":support::digest(b"translation")}
            },
            "connectionId":{"value":"approved-connection"},
            "connectionConfigurationDigest":support::digest(b"connection"),
            "credentialBindingId":{"value":"approved-binding"},
            "credentialConfigurationDigest":support::digest(b"binding"),
            "catalogPin":pin
        }
    })).unwrap()
}

impl ManagedPlanSourceLease for FixtureLease {
    fn primary_model(&self, original: &agent::AgentConfiguration) -> Result<plan::ResolvedModel, PlanError> {
        self.require_live()?;
        if original.description != "fixture configuration" {
            return Err(PlanError::SourceUnavailable);
        }
        Ok(primary_for(self.primary_protocol))
    }
}

fn managed(source: FixtureLease) -> ManagedPlanAdmission<FixtureOwners> {
    let owners = Arc::new(FixtureOwners {
        sources: std::collections::BTreeMap::from([(source.revision.agent_id.clone(), source)]),
        available: true,
        delegation_allowed: true,
    });
    ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), owners).unwrap()
}

fn managed_command(command: &session::CreateSession, model: plan::ResolvedModel) -> session::CreateSession {
    let mut command = command.clone();
    let mut value = plan::SessionExecutionPlan::decode_from_slice(&command.execution_plan.plan_bytes).unwrap();
    value.contract = RegisteredPlanDecoder::managed_primary_contract().into();
    value.model_access = plan::ModelAccessProfile {
        profile: Some(plan::model_access_profile::Profile::Managed(Box::new(
            plan::ManagedModels {
                primary: model.into(),
                auxiliary: vec![],
            },
        ))),
    }
    .into();
    command.execution_plan = support::stored_bytes(value.encode_to_vec()).into();
    command
}

async fn ready(
    admission: &ManagedPlanAdmission<FixtureOwners>,
    command: &session::CreateSession,
) -> Result<(ManagedReadyPlanIdentity, AdmissionLease), PlanError> {
    let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let key = SessionKey::new(NatsToken::new("fixture").unwrap(), &command.session_id).unwrap();
    let session = session::SessionStarted::decode_from_slice(&command.encode_to_vec()).unwrap();
    admission
        .authorize_ready_plan(ReadyPlanAdmission {
            caller: &caller,
            key: &key,
            session: &session,
            original_session: &session.encode_to_vec(),
        })
        .await
}

#[tokio::test]
async fn managed_ready_rechecks_independent_primary_and_retains_authority() {
    let (source, original, live) = fixture_material();
    let command = managed_command(&original, primary());
    let admission = managed(source.clone());
    assert_eq!(
        check(&adapter(source.clone()), &command).await.err(),
        Some(PlanError::UnsupportedContract)
    );
    assert_eq!(
        check(&admission, &original).await.err(),
        Some(PlanError::UnsupportedContract)
    );
    let lease = check(&admission, &command).await.unwrap();
    let (identity, ready_lease) = ready(&admission, &command).await.unwrap();
    assert_eq!(identity.session_key().session_id(), command.session_id);
    assert_eq!(identity.project_id().value, source.project_id());
    assert_eq!(identity.agent_revision(), &source.revision);
    assert_eq!(
        identity.plan_digest().as_slice(),
        command.execution_plan.plan_digest.value.as_slice()
    );
    assert_eq!(identity.primary(), &primary());
    assert_eq!(identity.primary_model_name(), "openai/gpt-4.1-2025-04-14");
    assert_eq!(
        identity.selection_digest().as_slice(),
        primary().route.model_selection_digest.value.as_slice()
    );
    let expected: [u8; 32] = Sha256::digest(primary().route.encode_to_vec()).into();
    assert_eq!(identity.route_digest(), &expected);
    assert_eq!(ready_lease.deadline(), source.deadline);
    live.send_replace(false);
    assert!(lease.require_live().is_err());
    assert!(ready_lease.require_live().is_err());
    assert_eq!(
        ready(&admission, &command).await.err(),
        Some(PlanError::AuthorityWithdrawn)
    );
}

#[tokio::test]
async fn managed_ready_accepts_each_reviewed_provider_protocol() {
    for (protocol, provider) in REVIEWED {
        let (mut source, original, live) = fixture_material();
        source.primary_protocol = protocol;
        let command = managed_command(&original, primary_for(protocol));
        let admission = managed(source);
        let created = check(&admission, &command).await.unwrap();
        let (identity, lease) = ready(&admission, &command).await.unwrap();
        assert_eq!(identity.primary_model_name(), format!("{provider}/gpt-4.1-2025-04-14"));
        assert_eq!(identity.primary(), &primary_for(protocol));

        live.send_replace(false);
        assert!(created.require_live().is_err(), "{protocol:?}");
        assert!(lease.require_live().is_err(), "{protocol:?}");
        for refused in [
            check(&admission, &command).await.err(),
            ready(&admission, &command).await.err(),
        ] {
            assert_eq!(refused, Some(PlanError::AuthorityWithdrawn), "{protocol:?}");
        }
    }
}

#[tokio::test]
async fn managed_create_and_ready_hold_each_reviewed_protocol_to_its_approved_route_and_model() {
    for (approved, _) in REVIEWED {
        let (mut source, original, _live) = fixture_material();
        source.primary_protocol = approved;
        let admission = managed(source);
        let mut other_model = primary_for(approved);
        let route = other_model.route.get_or_insert_default();
        route.provider_model.get_or_insert_default().value = "unapproved-model".into();
        let substitutes = REVIEWED
            .into_iter()
            .filter(|(proposed, _)| *proposed != approved)
            .map(|(proposed, _)| primary_for(proposed))
            .chain([other_model]);
        for substitute in substitutes {
            let command = managed_command(&original, substitute);
            for refused in [
                check(&admission, &command).await.err(),
                ready(&admission, &command).await.err(),
            ] {
                assert_eq!(refused, Some(PlanError::OriginalSourceMismatch), "{approved:?}");
            }
        }
    }
}

#[tokio::test]
async fn managed_create_and_ready_refuse_unreviewed_protocols_even_when_the_owner_approves_them() {
    for protocol in [
        ProviderProtocol::Unspecified,
        ProviderProtocol::GoogleGenerateContent,
        ProviderProtocol::GoogleRawPredict,
    ] {
        let (mut source, original, _live) = fixture_material();
        source.primary_protocol = protocol;
        let command = managed_command(&original, primary_for(protocol));
        let admission = managed(source);
        for refused in [
            check(&admission, &command).await.err(),
            ready(&admission, &command).await.err(),
        ] {
            assert_eq!(refused, Some(PlanError::UnsupportedRuntime), "{protocol:?}");
        }
    }

    // A value outside the vocabulary does not survive plan decoding.
    let (source, original, _live) = fixture_material();
    let mut unknown = primary();
    unknown.route.get_or_insert_default().protocol = Some(9.into());
    let command = managed_command(&original, unknown);
    assert_eq!(ready(&managed(source), &command).await.err(), Some(PlanError::Wire));
}

#[tokio::test]
async fn managed_ready_pins_the_original_configuration_and_effective_runtime_bytes() {
    let (mut source, original, _live) = fixture_material();
    let mut command = managed_command(&original, primary());
    let mut value = plan::SessionExecutionPlan::decode_from_slice(&command.execution_plan.plan_bytes).unwrap();

    // Move field 1 to the end so re-encoding the configuration would change its digest.
    let runtime_len = source.implementation.encode_to_vec().len();
    assert_eq!(&source.original[..2], &[10, u8::try_from(runtime_len).unwrap()]);
    source.original.rotate_left(2 + runtime_len);
    let configuration_digest: [u8; 32] = Sha256::digest(&source.original).into();
    let configuration = source.revision.configuration.get_or_insert_default();
    configuration.configuration_digest.get_or_insert_default().value = configuration_digest.to_vec();
    value.agent_revision = source.revision.clone().into();
    value.effective_configuration = source.revision.configuration.clone();

    // Exercise a projection distinct from both the empty settings and the native envelope.
    source.effective.configuration_bytes = vec![8, 1];
    let runtime_digest: [u8; 32] = Sha256::digest(&source.effective.configuration_bytes).into();
    source.effective.configuration_digest.get_or_insert_default().value = runtime_digest.to_vec();
    value.effective_runtime_configuration = source.effective.clone().into();
    command.execution_plan = support::stored_bytes(value.encode_to_vec()).into();

    let (identity, _) = ready(&managed(source.clone()), &command).await.unwrap();
    assert_eq!(identity.implementation(), &source.implementation);
    assert_eq!(identity.configuration_digest(), &configuration_digest);
    assert_eq!(identity.effective_runtime_digest(), &runtime_digest);
}

#[tokio::test]
async fn managed_create_and_ready_reject_tampered_runtime_pins() {
    let (source, original, _live) = fixture_material();
    let admission = managed(source);
    let mut command = managed_command(&original, primary());
    let plan = plan::SessionExecutionPlan::decode_from_slice(&command.execution_plan.plan_bytes).unwrap();
    for mutation in 0..6 {
        let mut value = plan.clone();
        let runtime = value.effective_runtime_configuration.get_or_insert_default();
        let error = match mutation {
            0 => {
                let implementation = value.implementation.get_or_insert_default();
                implementation.definition_digest.get_or_insert_default().value[0] ^= 1;
                PlanError::UnsupportedRuntime
            }
            1 => {
                runtime.configuration_bytes = vec![8, 1];
                PlanError::DigestMismatch
            }
            2 => {
                runtime.configuration_bytes = vec![8, 1];
                runtime.configuration_digest.get_or_insert_default().value = Sha256::digest([8, 1]).to_vec();
                PlanError::OriginalSourceMismatch
            }
            3 => {
                runtime.configuration_digest.get_or_insert_default().algorithm = "sha512".into();
                PlanError::DigestMismatch
            }
            4 => {
                let configuration = value.effective_configuration.get_or_insert_default();
                configuration
                    .configuration_digest
                    .get_or_insert_default()
                    .value
                    .truncate(31);
                PlanError::DigestMismatch
            }
            _ => {
                let configuration = value.effective_configuration.get_or_insert_default();
                configuration.configuration_digest.get_or_insert_default().value[0] ^= 1;
                value.agent_revision.get_or_insert_default().configuration = value.effective_configuration.clone();
                PlanError::OriginalSourceMismatch
            }
        };
        command.execution_plan = support::stored_bytes(value.encode_to_vec()).into();
        assert_eq!(
            check(&admission, &command).await.err(),
            Some(error.clone()),
            "{mutation}"
        );
        assert_eq!(ready(&admission, &command).await.err(), Some(error), "{mutation}");
    }
}

#[tokio::test]
async fn managed_create_and_ready_refuse_substitutions_even_with_a_fresh_plan_digest() {
    let (source, original, _live) = fixture_material();
    let admission = managed(source);
    for mutation in 0..11 {
        let mut model = primary();
        let route = model.route.get_or_insert_default();
        let error = match mutation {
            0 => {
                route.connection_id.get_or_insert_default().value = "different".into();
                PlanError::OriginalSourceMismatch
            }
            1 => {
                route.credential_configuration_digest.get_or_insert_default().value[0] ^= 1;
                PlanError::OriginalSourceMismatch
            }
            2 => {
                route.driver.get_or_insert_default().version = Some("other".into());
                PlanError::OriginalSourceMismatch
            }
            3 => {
                route.model_selection_digest.get_or_insert_default().value[0] ^= 1;
                PlanError::DigestMismatch
            }
            4 => {
                route
                    .catalog_pin
                    .get_or_insert_default()
                    .version_ref
                    .get_or_insert_default()
                    .version = "other".into();
                PlanError::InvalidPlan
            }
            5 => {
                route.provider_subject.get_or_insert_default().value = "unverified".into();
                PlanError::UnsupportedRuntime
            }
            6 => {
                route.protocol = None;
                PlanError::UnsupportedRuntime
            }
            7 => {
                route.contract_version = Some(2);
                PlanError::UnsupportedContract
            }
            8 => {
                route.protocol = Some(ProviderProtocol::BedrockConverse.into());
                PlanError::OriginalSourceMismatch
            }
            // An admitted protocol still has to match the approved source.
            9 => {
                route.protocol = Some(ProviderProtocol::BedrockModelInvoke.into());
                PlanError::OriginalSourceMismatch
            }
            _ => {
                model
                    .selection
                    .get_or_insert_default()
                    .parameters
                    .get_or_insert_default()
                    .configuration_bytes
                    .push(1);
                PlanError::DigestMismatch
            }
        };
        let command = managed_command(&original, model);
        assert_eq!(
            check(&admission, &command).await.err(),
            Some(error.clone()),
            "{mutation}"
        );
        assert_eq!(ready(&admission, &command).await.err(), Some(error), "{mutation}");
    }
}

#[tokio::test]
async fn managed_profile_refuses_delegation_even_when_the_general_policy_permits_it() {
    let fixture = delegation_fixture(None, "worker", true, true);
    let (source, _, _live) = fixture_material();
    let admission = managed(source);
    let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let key = SessionKey::new(NatsToken::new("fixture").unwrap(), "parent-example").unwrap();
    let child = SessionKey::new(key.namespace().clone(), "child-example").unwrap();
    let material = recovery_material(&fixture);
    let dispatch = admission
        .authorize_dispatch(trogon_session_store::DispatchAdmission {
            caller: &caller,
            key: &key,
            parent: &material.parent,
            original_parent: &material.parent.encode_to_vec(),
            command: &fixture.dispatch,
            original_command: &fixture.dispatch.encode_to_vec(),
            attempt: None,
        })
        .await;
    assert_eq!(dispatch.err(), Some(PlanError::UnsupportedRuntime));
    let recovery = admission
        .authorize_child(trogon_session_store::ChildAdmission {
            caller: &caller,
            parent_key: &key,
            child_key: &child,
            parent: &material.parent,
            original_parent: &material.parent.encode_to_vec(),
            dispatch: &material.dispatch,
            original_dispatch: &material.dispatch.encode_to_vec(),
            creation: &material.creation,
            dispatch_event_id: CommandId::new(uuid::Uuid::nil()).event_id(0),
            dispatch_ordinal: material.ordinal,
            parent_position: trogon_decider_runtime::StreamPosition::try_new(2).unwrap(),
            attempt: None,
        })
        .await;
    assert_eq!(recovery.err(), Some(PlanError::UnsupportedRuntime));
}

#[tokio::test]
async fn managed_route_digest_retains_the_original_nested_protobuf_encoding() {
    let (source, original, _live) = fixture_material();
    let admission = managed(source);
    let mut command = managed_command(&original, primary());
    let mut bytes = command.execution_plan.plan_bytes.clone();
    let mut route = primary().route.encode_to_vec();
    let offset = bytes.windows(route.len()).position(|window| window == route).unwrap();
    assert_eq!(&route[..2], &[8, 1]);
    route.rotate_left(2);
    bytes[offset..offset + route.len()].copy_from_slice(&route);
    command.execution_plan = support::stored_bytes(bytes).into();
    let (identity, _) = ready(&admission, &command).await.unwrap();
    assert_eq!(identity.primary(), &primary());
    let expected: [u8; 32] = Sha256::digest(route).into();
    assert_eq!(identity.route_digest(), &expected);
}

#[tokio::test]
async fn managed_profile_refuses_missing_owner_evidence_and_auxiliary_models() {
    let (mut source, mut original, _live) = fixture_material();
    let mut configuration = agent::AgentConfiguration::decode_from_slice(&source.original).unwrap();
    configuration.description = "no approved model".into();
    update_configuration(&mut source, &mut original, configuration);
    let admission = managed(source);
    let mut command = managed_command(&original, primary());
    assert_eq!(
        check(&admission, &command).await.err(),
        Some(PlanError::SourceUnavailable)
    );
    assert_eq!(
        ready(&admission, &command).await.err(),
        Some(PlanError::SourceUnavailable)
    );
    let mut value = plan::SessionExecutionPlan::decode_from_slice(&command.execution_plan.plan_bytes).unwrap();
    value.model_access = serde_json::from_value::<plan::ModelAccessProfile>(json!({
        "managed":{"primary":primary(), "auxiliary":[{"role":{"name":"compaction"}, "model":primary()}]}
    }))
    .unwrap()
    .into();
    command.execution_plan = support::stored_bytes(value.encode_to_vec()).into();
    assert_eq!(
        check(&admission, &command).await.err(),
        Some(PlanError::UnsupportedRuntime)
    );
    assert_eq!(
        ready(&admission, &command).await.err(),
        Some(PlanError::UnsupportedRuntime)
    );
}

#[tokio::test]
async fn managed_session_history_only_returns_the_current_ready_attempt() {
    let (_server, store, namespace) = session_store().await;
    let (source, original, live) = fixture_material();
    let command = managed_command(&original, primary());
    let codec = Arc::new(FixtureCodec);
    let runtime = SessionRuntime::new(store.clone(), Arc::new(managed(source.clone())), codec.clone());
    let key = SessionKey::new(namespace, &command.session_id).unwrap();
    let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let initial = runtime
        .create_session(
            &caller,
            &key,
            CommandId::new(uuid::Uuid::new_v4()),
            &command.encode_to_vec(),
        )
        .await
        .unwrap();
    let digest = command.execution_plan.plan_digest.as_option().unwrap();
    assert!(
        runtime
            .authorize_ready_attempt(&caller, &key, "attempt", digest)
            .await
            .unwrap()
            .is_none()
    );
    let head = append_ready(&store, &codec, &key, &command, initial).await;
    assert!(
        runtime
            .authorize_ready_attempt(&caller, &key, "other", digest)
            .await
            .unwrap()
            .is_none()
    );
    let mut wrong_digest = digest.clone();
    wrong_digest.value[0] ^= 1;
    assert!(
        runtime
            .authorize_ready_attempt(&caller, &key, "attempt", &wrong_digest)
            .await
            .unwrap()
            .is_none()
    );
    let (position, identity) = runtime
        .authorize_ready_attempt(&caller, &key, "attempt", digest)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(position, head);
    let evidence = runtime
        .authorize_ready_evidence(&caller, &key, "attempt", digest)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.position(), head);
    assert_eq!(evidence.locator().value, "fixture-ready");
    assert!(evidence.matches_attestation(b"ready evidence"));
    assert!(!evidence.matches_attestation(b"ready evidence!"));
    assert!(!evidence.matches_attestation(&command.execution_plan.plan_bytes));
    assert_eq!(evidence.identity().session_key(), &key);
    assert_eq!(identity.session_key(), &key);
    assert_eq!(identity.primary(), &primary());
    let mut replacement = source;
    replacement.revision.revision_number += 1;
    let other = SessionRuntime::new(store.clone(), Arc::new(managed(replacement)), codec.clone());
    assert!(matches!(
        other.authorize_ready_attempt(&caller, &key, "attempt", digest).await,
        Err(trogon_session_store::SessionError::Admission(error))
            if matches!(error.downcast_ref::<PlanError>(), Some(PlanError::OriginalSourceMismatch))
    ));

    let ended = session::ExecutionAttemptEnded {
        session_id: command.session_id.clone(),
        execution_attempt_id: "attempt".into(),
        outcome: session::AttemptOutcome::ATTEMPT_OUTCOME_FAILED.into(),
        ended_at: buffa_types::google::protobuf::Timestamp {
            seconds: 3,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let (mut started, mut ready) = attempt_facts(&command);
    started.previous_attempt_id = Some(ended.execution_attempt_id.clone());
    started.execution_attempt_id = "replacement".into();
    started.attempt_number = 2;
    started.started_at.get_or_insert_default().seconds = 4;
    ready.execution_attempt_id = started.execution_attempt_id.clone();
    ready.ready_at.get_or_insert_default().seconds = 5;
    let claim = ready.ready_attestation_ref.get_or_insert_default();
    claim.storage_ref.get_or_insert_default().value = "replacement-ready".into();
    claim.digest.get_or_insert_default().value = Sha256::digest(b"replacement evidence").to_vec();

    let pending = append_facts(
        &store,
        &codec,
        &key,
        head,
        [
            (session::ExecutionAttemptEnded::FULL_NAME, ended.encode_to_vec()),
            (session::ExecutionAttemptStarted::FULL_NAME, started.encode_to_vec()),
        ],
    )
    .await;
    for attempt in ["attempt", "replacement"] {
        assert!(
            runtime
                .authorize_ready_evidence(&caller, &key, attempt, digest)
                .await
                .unwrap()
                .is_none()
        );
    }
    let head = append_facts(
        &store,
        &codec,
        &key,
        pending,
        [(session::ExecutionAttemptReady::FULL_NAME, ready.encode_to_vec())],
    )
    .await;
    assert!(
        runtime
            .authorize_ready_evidence(&caller, &key, "attempt", digest)
            .await
            .unwrap()
            .is_none()
    );
    let current = runtime
        .authorize_ready_evidence(&caller, &key, "replacement", digest)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.position(), head);
    assert_eq!(current.locator().value, "replacement-ready");
    assert_eq!(current.identity().route_digest(), evidence.identity().route_digest());
    assert!(current.matches_attestation(b"replacement evidence"));
    assert!(!current.matches_attestation(b"ready evidence"));

    let terminal = session::SessionCancelled {
        session_id: command.session_id.clone(),
        reason: session::SessionCancellationReason::SESSION_CANCELLATION_REASON_POLICY.into(),
        ..Default::default()
    };
    append_facts(
        &store,
        &codec,
        &key,
        head,
        [(session::SessionCancelled::FULL_NAME, terminal.encode_to_vec())],
    )
    .await;
    assert!(
        runtime
            .authorize_ready_attempt(&caller, &key, "replacement", digest)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .authorize_ready_evidence(&caller, &key, "replacement", digest)
            .await
            .unwrap()
            .is_none()
    );
    live.send_replace(false);
    assert!(
        runtime
            .authorize_ready_attempt(&caller, &key, "replacement", digest)
            .await
            .is_err()
    );
}
