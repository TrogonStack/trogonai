fn main() {
    connectrpc_build::Config::new()
        .files(&[
            "proto/durable_nats/v1/common.proto",
            "proto/durable_nats/v1/cancel.proto",
            "proto/durable_nats/v1/compensation.proto",
            "proto/durable_nats/v1/engine.proto",
            "proto/durable_nats/v1/promise.proto",
            "proto/durable_nats/v1/signal.proto",
            "proto/durable_nats/v1/task.proto",
            "proto/durable_nats/v1/schedule.proto",
            "proto/durable_nats/v1/worker.proto",
        ])
        .includes(&["proto/"])
        .include_file("_connectrpc.rs")
        .compile()
        .unwrap();
}
