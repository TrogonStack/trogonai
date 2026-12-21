use anyhow::Result;
use tokio::sync::mpsc::channel;
use trogon_sandbox_virtax_control::method;

use super::read_from;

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
