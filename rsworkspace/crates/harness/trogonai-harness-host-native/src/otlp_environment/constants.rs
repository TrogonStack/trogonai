use std::time::Duration;

/// The switch that turns exporting on.
pub(super) const ENABLE_VARIABLE: &str = "TROGONAI_AGENT_TELEMETRY";

/// The variable that names the exporter component to load.
pub const COMPONENT_VARIABLE: &str = "TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT";

/// How long a process should wait at exit for the last send.
pub const EXIT_FLUSH: Duration = Duration::from_secs(2);

/// The only OTLP protocol the component speaks.
pub(super) const PROTOCOL: &str = "http/protobuf";

/// The export timeout when `OTEL_EXPORTER_OTLP_TIMEOUT` does not set one,
/// as the specification defines it.
pub(super) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// The agent's name in span names and `gen_ai.agent.name`, and the
/// `service.name` when the environment sets none.
pub(super) const AGENT_NAME: &str = "trogonai";
