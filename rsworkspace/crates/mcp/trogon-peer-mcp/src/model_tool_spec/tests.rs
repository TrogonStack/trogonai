use std::collections::BTreeSet;

use serde_json::Value;

use super::ModelToolSpec;
use super::constants::{ACKNOWLEDGE, ROSTER, SEND, STATUS};
use crate::model_tool_definitions::model_tool;
use crate::team_tool_definitions::team_tool;
use crate::team_tool_spec::constants::{
    CHANNEL_JOIN, CHANNEL_LEAVE, CHANNEL_LIST, CHANNEL_MARK_READ, CHANNEL_POST, CHANNEL_READ, JOB_GET,
    JOB_SUBMIT_REVIEW, JOB_SUBMIT_STEP_RESULT, WORK_CLAIM, WORK_COMPLETE, WORK_GET, WORK_LIST, WORK_RENEW,
};

#[test]
fn argument_specs_match_the_advertised_input_schemas() {
    for (spec, schema) in [
        (&ROSTER, model_tool(ROSTER.name).map(|tool| tool.input_schema)),
        (&SEND, model_tool(SEND.name).map(|tool| tool.input_schema)),
        (&STATUS, model_tool(STATUS.name).map(|tool| tool.input_schema)),
        (&ACKNOWLEDGE, model_tool(ACKNOWLEDGE.name).map(|tool| tool.input_schema)),
        (
            &CHANNEL_LIST,
            team_tool(CHANNEL_LIST.name).map(|tool| tool.input_schema),
        ),
        (
            &CHANNEL_READ,
            team_tool(CHANNEL_READ.name).map(|tool| tool.input_schema),
        ),
        (
            &CHANNEL_JOIN,
            team_tool(CHANNEL_JOIN.name).map(|tool| tool.input_schema),
        ),
        (
            &CHANNEL_LEAVE,
            team_tool(CHANNEL_LEAVE.name).map(|tool| tool.input_schema),
        ),
        (
            &CHANNEL_MARK_READ,
            team_tool(CHANNEL_MARK_READ.name).map(|tool| tool.input_schema),
        ),
        (
            &CHANNEL_POST,
            team_tool(CHANNEL_POST.name).map(|tool| tool.input_schema),
        ),
        (&WORK_LIST, team_tool(WORK_LIST.name).map(|tool| tool.input_schema)),
        (&WORK_GET, team_tool(WORK_GET.name).map(|tool| tool.input_schema)),
        (&WORK_CLAIM, team_tool(WORK_CLAIM.name).map(|tool| tool.input_schema)),
        (&WORK_RENEW, team_tool(WORK_RENEW.name).map(|tool| tool.input_schema)),
        (
            &WORK_COMPLETE,
            team_tool(WORK_COMPLETE.name).map(|tool| tool.input_schema),
        ),
        (&JOB_GET, team_tool(JOB_GET.name).map(|tool| tool.input_schema)),
        (
            &JOB_SUBMIT_STEP_RESULT,
            team_tool(JOB_SUBMIT_STEP_RESULT.name).map(|tool| tool.input_schema),
        ),
        (
            &JOB_SUBMIT_REVIEW,
            team_tool(JOB_SUBMIT_REVIEW.name).map(|tool| tool.input_schema),
        ),
    ] {
        let schema = schema.as_deref();
        let properties: BTreeSet<&str> = schema
            .and_then(|schema| schema.get("properties"))
            .and_then(Value::as_object)
            .map(|properties| properties.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let required: BTreeSet<&str> = schema
            .and_then(|schema| schema.get("required"))
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        assert_eq!(properties, names(spec, |_| true), "{} fields", spec.name);
        assert_eq!(required, names(spec, |field| field.required), "{} required", spec.name);
    }
}

fn names(spec: &ModelToolSpec, keep: impl Fn(&super::FieldSpec) -> bool) -> BTreeSet<&str> {
    spec.fields
        .iter()
        .filter(|field| keep(field))
        .map(|field| field.name)
        .collect()
}
