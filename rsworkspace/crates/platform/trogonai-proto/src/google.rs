#[cfg(any(feature = "decider", feature = "grpc-nats-micro"))]
pub use trogonai_base_proto::google::rpc;

#[cfg(any(feature = "schedules", feature = "secrets-exchange"))]
pub use trogonai_base_proto::google::r#type;
