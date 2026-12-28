/// The text is not a [`TemplateName`](crate::TemplateName).
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("a template is an image name such as alpine or registry.example/alpine:3.24")]
pub struct TemplateNameError;
