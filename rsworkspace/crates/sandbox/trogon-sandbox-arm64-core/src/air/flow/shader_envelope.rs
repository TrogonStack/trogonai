use super::shader_binding::ShaderBinding;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShaderEnvelope {
    pub wgsl: String,
    pub entry_point: &'static str,
    pub bindings: Vec<ShaderBinding>,
}
