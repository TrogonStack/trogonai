//! The shapes a request arrives in and is answered with.
use super::*;
use uuid::Uuid;

pub(super) type Binding = [u8; 32];
pub(super) type Reply = Result<Response, Code>;

pub(super) struct Form(HashMap<String, String>);
impl Form {
    pub(super) fn parse(body: &[u8]) -> Result<Self, Code> {
        let mut fields = HashMap::new();
        for (k, v) in url::form_urlencoded::parse(body) {
            if fields.insert(k.into_owned(), v.into_owned()).is_some() {
                return Err(constants::BAD);
            }
        }
        Ok(Self(fields))
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    pub fn only(&self, keys: &[&str]) -> Result<(), Code> {
        if self.0.keys().any(|key| !keys.contains(&key.as_str())) {
            return Err(constants::BAD);
        }
        Ok(())
    }
}

pub fn slot(form: &Form) -> Result<usize, Code> {
    match form.get("slot") {
        Some("personal") => Ok(0),
        Some("work") => Ok(1),
        _ => Err(constants::BAD),
    }
}

pub(super) fn conflict(reason: &str) -> Response {
    (Code::CONFLICT, Json(wire::ErrorBody { error: reason })).into_response()
}

pub enum Access {
    Models,
    Responses(String),
    Both(String),
}

pub enum Operation {
    Models,
    Responses {
        model: String,
        body: bytes::Bytes,
        key: Uuid,
    },
}

impl Operation {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Models => "models",
            Self::Responses { .. } => "responses",
        }
    }
}
