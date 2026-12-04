use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Consistency {
    fully_consistent: bool,
}

impl Consistency {
    pub(super) fn fully_consistent() -> Self {
        Self { fully_consistent: true }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ObjectReference<'a> {
    pub object_type: &'a str,
    pub object_id: &'a str,
}

#[derive(Serialize)]
pub(super) struct SubjectReference<'a> {
    pub object: ObjectReference<'a>,
}
