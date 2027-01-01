use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct SessionInputWire {
    pub(crate) data: String,
}
