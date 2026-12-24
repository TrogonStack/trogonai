use std::collections::BTreeMap;

use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct CreateInstanceBody<'a> {
    pub template: &'a str,
    pub name: &'a str,
    pub resources: ResourcesBody,
    pub metadata: BTreeMap<&'a str, &'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub public_ports: Vec<PublicPortBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct ResourcesBody {
    pub cpu: u32,
    pub memory: u32,
}

#[derive(Serialize)]
pub(crate) struct PublicPortBody {
    pub port: u16,
}

#[derive(Serialize)]
pub(crate) struct DeniedBody {
    pub outcome: &'static str,
    pub kind: &'static str,
    pub reason: String,
}

#[derive(Serialize)]
pub(crate) struct ExecBody<'a> {
    pub command: &'a str,
}
