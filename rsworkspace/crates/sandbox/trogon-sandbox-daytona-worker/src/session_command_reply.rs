use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct SessionCommandReply {
    pub(crate) id: String,
}
