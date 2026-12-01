use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn { fix: &'static str },
    Fail { fix: &'static str },
}
