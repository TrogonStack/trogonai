use serde::Serialize;
use serde_json::Value;
use trogon_atlas_core::{entity_id, entity_kind, transcode};
use trogon_atlas_proto::{self as pb, entity::Kind};
use trogon_atlas_server::validation;
use trogon_atlas_store::StoredEntity;

use crate::Failure;

const MAX_ENTITIES: usize = 512;
const MAX_MODEL_MEMBERS: usize = 256;
const MAX_SCENARIOS: usize = 1024;

#[derive(Serialize)]
pub(super) struct Analysis {
    execution: &'static str,
    model: Value,
    input_scope: &'static str,
    type_bindings: &'static str,
    full_rpc_parity: bool,
    mathematical_verification: bool,
    verdict: &'static str,
    suites: Vec<Suite>,
}

#[derive(Serialize)]
struct Suite {
    id: &'static str,
    subjects_examined: usize,
    subjects: Vec<Subject>,
    findings: Vec<Value>,
}

#[derive(Serialize)]
struct Subject {
    kind: &'static str,
    id: Value,
    scenario_ids: Vec<String>,
}

pub(super) fn run(
    scope: &pb::AttestedScope,
    entities: Vec<pb::Entity>,
) -> Result<Analysis, Failure> {
    let lens = scope.lens.as_ref().ok_or(Failure::AnalysisScope)?;
    if !lens.unrestricted || !lens.namespaces.is_empty() || entities.len() > MAX_ENTITIES {
        return Err(Failure::AnalysisScope);
    }
    let expected = scope
        .event_model_id
        .as_ref()
        .ok_or(Failure::AnalysisScope)?;
    let models = entities
        .iter()
        .filter_map(|entity| match entity.kind.as_ref() {
            Some(Kind::EventModel(model)) if model.id.as_ref() == Some(expected) => Some(model),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [model] = models.as_slice() else {
        return Err(Failure::AnalysisScope);
    };
    if model.members.len() > MAX_MODEL_MEMBERS {
        return Err(Failure::AnalysisScope);
    }
    let all = entities
        .iter()
        .cloned()
        .map(|entity| StoredEntity {
            entity,
            etag: String::new(),
        })
        .collect::<Vec<_>>();
    let mut scenario_entities = Vec::new();
    let mut scenario_count = 0usize;
    for stored in &all {
        let kind = entity_kind(&stored.entity).ok_or(Failure::AnalysisScope)?;
        let id = entity_id(&stored.entity).ok_or(Failure::AnalysisScope)?;
        if id.namespace != expected.namespace
            || !model
                .members
                .iter()
                .any(|member| member.kind == kind as i32 && member.id.as_ref() == Some(id))
        {
            continue;
        }
        let ids = match stored.entity.kind.as_ref() {
            Some(Kind::CommandSlice(slice)) => slice
                .scenarios
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>(),
            Some(Kind::ReadModelSlice(slice)) => slice
                .scenarios
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>(),
            Some(Kind::AutomationSlice(slice)) => slice
                .scenarios
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>(),
            _ => continue,
        };
        let count = ids.len();
        scenario_count = scenario_count.saturating_add(count);
        if scenario_count > MAX_SCENARIOS {
            return Err(Failure::AnalysisScope);
        }
        scenario_entities.push((
            &stored.entity,
            Subject {
                kind: kind.as_str_name(),
                id: id_value(id),
                scenario_ids: ids,
            },
        ));
    }
    let model_findings = validation::validate_model(model, &all);
    let scenario_findings = scenario_entities
        .iter()
        .flat_map(|(entity, _)| validation::validate_scenarios(entity, &all))
        .collect::<Vec<_>>();
    let verdict = if model_findings.is_empty() && scenario_findings.is_empty() {
        "no-findings"
    } else {
        "findings"
    };
    Ok(Analysis {
        execution: "executed",
        model: id_value(expected),
        input_scope: "exported-closure-only",
        type_bindings: "builtin-only",
        full_rpc_parity: false,
        mathematical_verification: false,
        verdict,
        suites: vec![
            Suite {
                id: "model-and-strategic",
                subjects_examined: 1,
                subjects: vec![Subject {
                    kind: pb::EntityKind::EventModel.as_str_name(),
                    id: id_value(expected),
                    scenario_ids: vec![],
                }],
                findings: findings(model_findings)?,
            },
            Suite {
                id: "model-local-scenarios",
                subjects_examined: scenario_entities.len(),
                subjects: scenario_entities
                    .into_iter()
                    .map(|(_, subject)| subject)
                    .collect(),
                findings: findings(scenario_findings)?,
            },
        ],
    })
}

fn findings(issues: Vec<pb::ValidationIssue>) -> Result<Vec<Value>, Failure> {
    issues
        .iter()
        .map(|issue| {
            let text = transcode::message_to_json(
                "trogonatlas.validation.v1alpha1.ValidationIssue",
                issue,
            )
            .map_err(|_| Failure::AnalysisResponse)?;
            serde_json::from_str(&text).map_err(|_| Failure::AnalysisResponse)
        })
        .collect()
}

fn id_value(id: &pb::Id) -> Value {
    serde_json::json!({"namespace":id.namespace,"slug":id.slug,"version":id.version.to_string()})
}
