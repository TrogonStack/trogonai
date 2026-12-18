#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Answer {
    #[prost(message, tag = "2")]
    PreReceive(super::PreReceiveResponse),
    #[prost(message, tag = "3")]
    PostReceive(super::PostReceiveResponse),
}
