//! The subset of `enroute.hook.v1alpha1` the gateway reads and writes.
//!
//! Field numbers come from Enroute's `hook.proto` and `common.proto`. Fields the gateway has no
//! use for are left out, and a decoder skips unknown fields, so a newer Enroute stays readable.
//! `context` is left out on purpose: it may hold credential material and is never forwarded.

#[derive(Clone, PartialEq, prost::Message)]
pub struct RepoKey {
    #[prost(string, tag = "1")]
    pub key: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ObjectId {
    #[prost(string, tag = "1")]
    pub hex: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RefCommand {
    #[prost(string, tag = "1")]
    pub refname: String,
    #[prost(message, optional, tag = "2")]
    pub old_object_id: Option<ObjectId>,
    #[prost(message, optional, tag = "3")]
    pub new_object_id: Option<ObjectId>,
    #[prost(bool, tag = "4")]
    pub force: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PreReceiveRequest {
    #[prost(message, optional, tag = "1")]
    pub repo: Option<RepoKey>,
    #[prost(string, tag = "2")]
    pub actor: String,
    #[prost(message, repeated, tag = "3")]
    pub commands: Vec<RefCommand>,
    #[prost(string, repeated, tag = "5")]
    pub push_options: Vec<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PostReceiveRequest {
    #[prost(message, optional, tag = "1")]
    pub repo: Option<RepoKey>,
    #[prost(string, tag = "2")]
    pub actor: String,
    #[prost(message, repeated, tag = "3")]
    pub commands: Vec<RefCommand>,
    #[prost(string, repeated, tag = "5")]
    pub push_options: Vec<String>,
}

/// Stands for a call the gateway recognises and does not serve; its fields are skipped.
#[derive(Clone, PartialEq, prost::Message)]
pub struct UnsupportedRequest {}

#[derive(Clone, PartialEq, prost::Message)]
pub struct HookRequest {
    #[prost(oneof = "hook_request::Call", tags = "1, 2, 3, 4")]
    pub call: Option<hook_request::Call>,
}

pub mod hook_request {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum Judgement {
    Unspecified = 0,
    Allow = 1,
    Refuse = 2,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RefJudgement {
    #[prost(string, tag = "1")]
    pub refname: String,
    #[prost(enumeration = "Judgement", tag = "2")]
    pub judgement: i32,
    #[prost(string, tag = "3")]
    pub reason: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PreReceiveResponse {
    #[prost(message, repeated, tag = "1")]
    pub judgements: Vec<RefJudgement>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct PostReceiveResponse {
    #[prost(string, repeated, tag = "1")]
    pub messages: Vec<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct HookResponse {
    #[prost(oneof = "hook_response::Answer", tags = "2, 3")]
    pub answer: Option<hook_response::Answer>,
}

pub mod hook_response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Answer {
        #[prost(message, tag = "2")]
        PreReceive(super::PreReceiveResponse),
        #[prost(message, tag = "3")]
        PostReceive(super::PostReceiveResponse),
    }
}

#[cfg(test)]
mod tests;
