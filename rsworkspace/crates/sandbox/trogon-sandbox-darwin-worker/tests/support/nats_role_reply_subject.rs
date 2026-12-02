#[derive(PartialEq, Eq)]
pub(super) struct ReplySubject(String);

#[derive(Debug, thiserror::Error)]
#[error("invalid NATS probe reply subject")]
pub(super) struct ReplySubjectError;

impl ReplySubject {
    pub(super) fn parse(value: &str) -> Result<Self, ReplySubjectError> {
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'*' | b'>'))
            || value.split('.').any(str::is_empty)
        {
            return Err(ReplySubjectError);
        }
        Ok(Self(value.to_owned()))
    }
}
