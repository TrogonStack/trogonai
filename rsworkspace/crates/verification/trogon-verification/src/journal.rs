#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub kind: String,
    pub key: String,
    pub sequence: u64,
    pub bytes: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum AppendError {
    #[error("another project decision committed first")]
    Conflict,
    #[error("publish outcome unknown: {0}")]
    Unknown(String),
    #[error("journal unavailable: {0}")]
    Unavailable(String),
}

#[allow(async_fn_in_trait)]
pub trait Journal {
    async fn read(&self, project: &str) -> anyhow::Result<Vec<Stored>>;
    async fn append(&self, project: &str, kind: &str, key: &str, head: u64, bytes: Vec<u8>)
    -> Result<u64, AppendError>;
}

pub fn valid_token(value: &str) -> bool {
    (1..=96).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}
