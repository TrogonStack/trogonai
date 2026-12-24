#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Call {
    #[prost(message, tag = "1")]
    Authorize(super::UnsupportedRequest),
    #[prost(message, tag = "2")]
    PreReceive(super::PreReceiveRequest),
    #[prost(message, tag = "3")]
    PostReceive(super::PostReceiveRequest),
    #[prost(message, tag = "4")]
    VisibleRefs(super::UnsupportedRequest),
}
