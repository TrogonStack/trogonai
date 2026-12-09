/// A template name was empty, too long, or held a character a template name cannot.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("a template name is 1 to 128 letters, digits, or - _ . / @ :")]
pub struct InstaboxTemplateError;
