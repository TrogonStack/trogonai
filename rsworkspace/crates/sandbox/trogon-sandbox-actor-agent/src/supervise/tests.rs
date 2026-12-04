use std::io::{Error, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::ReadBuf;

use super::*;

/// Yields one chunk, then an io error instead of end of file.
struct BrokenPipe {
    sent: bool,
}

impl AsyncRead for BrokenPipe {
    fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.sent {
            return Poll::Ready(Err(Error::from(ErrorKind::BrokenPipe)));
        }
        self.sent = true;
        buf.put_slice(b"partial");
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_read_error_is_forwarded_as_a_failure_and_not_as_end_of_file() {
    let (tx, mut rx) = mpsc::channel(8);
    forward(BrokenPipe { sent: false }, OutputStream::Stderr, tx).await;

    assert!(matches!(rx.recv().await, Some(ReaderEvent::Data(OutputStream::Stderr, data)) if data == b"partial"));
    assert!(
        matches!(rx.recv().await, Some(ReaderEvent::Failed(OutputStream::Stderr, error)) if error.kind() == ErrorKind::BrokenPipe)
    );
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn a_clean_end_of_file_still_ends_the_reader_quietly() {
    let (tx, mut rx) = mpsc::channel(8);
    forward(&b"done"[..], OutputStream::Stdout, tx).await;

    assert!(matches!(rx.recv().await, Some(ReaderEvent::Data(OutputStream::Stdout, data)) if data == b"done"));
    assert!(rx.recv().await.is_none());
}

#[test]
fn a_read_failure_turns_a_clean_exit_into_a_reported_failure() {
    let output = CommandOutput {
        stderr: b"warn".to_vec(),
        ..Default::default()
    };
    let output = report_read_failures(output, &["failed to read command stdout: broken pipe".to_owned()]);
    assert_eq!(output.exit_code, OUTPUT_READ_FAILED_EXIT_CODE);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "warn\nfailed to read command stdout: broken pipe"
    );
}

#[test]
fn no_read_failure_leaves_the_output_alone() {
    let output = report_read_failures(CommandOutput::default(), &[]);
    assert_eq!(output.exit_code, 0);
    assert!(output.stderr.is_empty());
}
