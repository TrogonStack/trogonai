use std::io::{BufRead, Read, stdin};

use anyhow::{Result, ensure};
use prost_reflect::{DynamicMessage, MethodDescriptor};
use tokio::sync::mpsc::{Receiver, Sender, channel};
use trogon_sandbox_virtax_control::parse;

const MAX_JSON: u64 = 8 * 1024 * 1024;

type Input = Receiver<Result<DynamicMessage>>;

pub(super) async fn read(method: &MethodDescriptor) -> Result<(DynamicMessage, Input)> {
    let (send, mut receive) = channel(2);
    let method = method.clone();
    // A blocked terminal read must not keep the process alive after cancellation or server EOF.
    std::thread::Builder::new().spawn(move || {
        if let Err(error) = read_from(stdin().lock(), &method, &send) {
            let _ = send.blocking_send(Err(error));
        }
    })?;
    let first = receive
        .recv()
        .await
        .ok_or_else(|| anyhow::anyhow!("missing request"))??;
    Ok((first, receive))
}

fn read_from(mut reader: impl BufRead, method: &MethodDescriptor, send: &Sender<Result<DynamicMessage>>) -> Result<()> {
    loop {
        let mut bytes = Vec::new();
        let mut limited = reader.by_ref().take(MAX_JSON + 1);
        if method.is_client_streaming() {
            if limited.read_until(b'\n', &mut bytes)? == 0 {
                break;
            }
        } else {
            limited.read_to_end(&mut bytes)?;
        }
        ensure!(bytes.len() as u64 <= MAX_JSON, "JSON request exceeds 8 MiB");
        if send.blocking_send(Ok(parse(method, &bytes)?)).is_err() || !method.is_client_streaming() {
            break;
        }
    }
    Ok(())
}

pub(super) async fn forward(mut input: Input, output: Sender<DynamicMessage>) -> Result<()> {
    while let Some(message) = input.recv().await {
        if output.send(message?).await.is_err() {
            break;
        }
    }
    // Half-close the request stream and leave the response side running.
    drop(output);
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogon_sandbox_virtax_control::method;

    #[test]
    fn unary_reads_one_document_and_streams_reject_invalid_followup_frames() -> Result<()> {
        let (send, mut recv) = channel(2);
        read_from(&b"{\n}\n"[..], &method("Cluster.Version")?, &send)?;
        assert!(recv.try_recv()?.is_ok());
        assert!(read_from(&b"{}\n{}"[..], &method("Cluster.Version")?, &send).is_err());
        assert!(read_from(&b"{}\n{}\ninvalid"[..], &method("Fs.Write")?, &send).is_err());
        assert!(recv.try_recv()?.is_ok());
        assert!(recv.try_recv()?.is_ok());
        Ok(())
    }
}
