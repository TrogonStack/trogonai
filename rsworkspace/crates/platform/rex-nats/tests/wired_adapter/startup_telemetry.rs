use std::path::Path;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::time::timeout;
use trogon_nats::{CredentialValue, NatsAuth};

use super::{BOUND, Broker};

const MAX_EXPORT_BYTES: usize = 1024 * 1024;
const MISSING_STREAM: &str = "JetStream stream REX_EVENTS does not exist";

pub(super) async fn assert_validation_failure_exported(server: &Broker, socket: &Path) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind OTLP receiver");
    let endpoint = format!("http://{}", listener.local_addr().expect("OTLP address"));
    let logs = tempfile::tempdir().expect("log directory");
    let NatsAuth::Token(CredentialValue::Literal(token)) = &server.config.auth else {
        panic!("expected test broker token");
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_rex-nats"));
    child
        .env_clear()
        .env("REX_HOST_ALIAS", "host-a")
        .env("REX_SOCKET", socket)
        .env("NATS_URL", server._server.address())
        .env("NATS_CA", server._server.ca())
        .env("NATS_TOKEN", token.as_str())
        .env("TROGON_LOG_DIR", logs.path())
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint)
        .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json")
        // The periodic log export must not run before the test deadline.
        .env("OTEL_BLRP_SCHEDULE_DELAY", "60000")
        .kill_on_drop(true);

    timeout(BOUND, async {
        let output = child.output();
        tokio::pin!(output);
        let mut exported = false;
        let exit = loop {
            tokio::select! {
                result = &mut output => break result.expect("run rex-nats"),
                incoming = listener.accept() => {
                    exported |= receive_export(incoming.expect("accept OTLP request").0).await;
                }
            }
        };
        assert!(!exit.status.success());
        assert!(String::from_utf8_lossy(&exit.stderr).contains(MISSING_STREAM));
        assert!(
            exported,
            "the collector did not receive the stream validation error and its cause before exit"
        );
    })
    .await
    .expect("timed out stopping rex-nats after startup failure");
}

async fn receive_export(mut stream: TcpStream) -> bool {
    let mut reader = BufReader::new((&mut stream).take(MAX_EXPORT_BYTES as u64));
    let mut line = String::new();
    reader.read_line(&mut line).await.expect("HTTP request line");
    let logs = line.starts_with("POST /v1/logs ");
    let mut length = None;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).await.expect("HTTP header");
        assert_ne!(read, 0, "truncated OTLP headers");
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().expect("HTTP content length"));
        }
    }
    let length = length.expect("OTLP request with a known length");
    assert!(length <= MAX_EXPORT_BYTES);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.expect("OTLP request body");
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await
        .expect("acknowledge OTLP export");
    logs && contains_validation_error(&serde_json::from_slice(&body).expect("OTLP JSON"))
}

fn contains_validation_error(batch: &Value) -> bool {
    batch["resourceLogs"]
        .as_array()
        .expect("resource logs")
        .iter()
        .flat_map(|resource| resource["scopeLogs"].as_array().expect("scope logs"))
        .flat_map(|scope| scope["logRecords"].as_array().expect("log records"))
        .any(|record| {
            record["severityText"] == "ERROR"
                && record["body"]["stringValue"] == "Rex NATS event stream validation failed"
                && record["attributes"].as_array().is_some_and(|attributes| {
                    attributes.iter().any(|attribute| {
                        attribute["key"] == "error" && attribute["value"]["stringValue"] == MISSING_STREAM
                    })
                })
        })
}
