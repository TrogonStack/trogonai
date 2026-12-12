use super::*;
use crate::CpuStop;
use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, BufReader, DuplexStream, ReadBuf};
use tokio::sync::{oneshot, watch};

type TestResult = Result<()>;
const ID: &str = "synthetic-capture";
const REQUEST: &[u8] = b"{\"op\":\"snapshot\",\"id\":\"synthetic-capture\",\"guest_synced\":true}\n";

struct Input {
    inner: DuplexStream,
    written: Arc<AtomicUsize>,
    first_write: Option<oneshot::Sender<()>>,
}
impl AsyncWrite for Input {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, bytes);
        if let Poll::Ready(Ok(n)) = result {
            this.written.fetch_add(n, Ordering::SeqCst);
            if let Some(signal) = this.first_write.take() {
                let _ = signal.send(());
            }
        }
        result
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
struct Host {
    input: Option<Input>,
}
impl SnapshotHost for Host {
    type Input = Input;
    fn snapshot_input(&mut self) -> Option<&mut Self::Input> {
        self.input.as_mut()
    }
}
struct Events {
    inner: BufReader<DuplexStream>,
    consumed: Arc<AtomicUsize>,
    first_consumption: Option<oneshot::Sender<()>>,
}
impl AsyncRead for Events {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buffer)
    }
}
impl AsyncBufRead for Events {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        Pin::new(&mut self.get_mut().inner).poll_fill_buf(cx)
    }
    fn consume(self: Pin<&mut Self>, amount: usize) {
        let this = self.get_mut();
        Pin::new(&mut this.inner).consume(amount);
        this.consumed.fetch_add(amount, Ordering::SeqCst);
        if let Some(signal) = this.first_consumption.take() {
            let _ = signal.send(());
        }
    }
}
#[derive(Clone, Copy)]
enum Blocked {
    PartialWrite,
    PartialReceipt,
    BusyRetry,
}

async fn stop_during(blocked: Blocked, reason: CpuStop) -> TestResult {
    let capacity = if matches!(blocked, Blocked::PartialWrite) {
        1
    } else {
        4096
    };
    let (input, _input_peer) = tokio::io::duplex(capacity);
    let (events, mut _event_peer) = tokio::io::duplex(4096);
    let initial = match blocked {
        Blocked::PartialWrite => &b""[..],
        Blocked::PartialReceipt => b"{\"state\":\"snapshot_saved\",\"id\":\"synthetic-cap",
        Blocked::BusyRetry => {
            b"{\"state\":\"snapshot_refused\",\"id\":\"synthetic-capture\",\"reason\":\"guest_busy\"}\n"
        }
    };
    _event_peer.write_all(initial).await?;
    let written = Arc::new(AtomicUsize::new(0));
    let consumed = Arc::new(AtomicUsize::new(0));
    let (signal, entered) = oneshot::channel();
    let (write_signal, read_signal) = if matches!(blocked, Blocked::PartialWrite) {
        (Some(signal), None)
    } else {
        (None, Some(signal))
    };
    let child = Arc::new(Mutex::new(Host {
        input: Some(Input {
            inner: input,
            written: Arc::clone(&written),
            first_write: write_signal,
        }),
    }));
    let owned = Arc::clone(&child);
    let mut events = Events {
        inner: BufReader::new(events),
        consumed: Arc::clone(&consumed),
        first_consumption: read_signal,
    };
    let (sender, outcome) = watch::channel(None);
    let budget = CaptureBudget::new(Some(outcome));
    let mut task = tokio::spawn(async move {
        request(
            &owned,
            &mut events,
            ID,
            REQUEST,
            &budget,
            Instant::now() + Duration::from_secs(90),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(1), entered).await??;
    ensure!(
        child.try_lock().is_err(),
        "capture transport did not hold the child mutex"
    );
    match blocked {
        Blocked::PartialWrite => ensure!(
            written.load(Ordering::SeqCst) > 0 && written.load(Ordering::SeqCst) < REQUEST.len(),
            "write fixture did not stop partway through the real request"
        ),
        Blocked::PartialReceipt | Blocked::BusyRetry => ensure!(
            consumed.load(Ordering::SeqCst) == initial.len(),
            "capture transport did not consume the partial/busy receipt"
        ),
    }
    sender.send_replace(Some(reason));
    let result = tokio::time::timeout(Duration::from_millis(250), &mut task).await;
    if result.is_err() {
        task.abort();
        let _ = task.await;
    }
    let result = result.context("CPU stop did not preempt the capture transport")??;
    let error = result.err().context("capture succeeded after CPU stop")?;
    ensure!(
        error.downcast_ref::<CpuStop>() == Some(&reason),
        "capture replaced its typed CPU stop reason"
    );
    ensure!(
        child.try_lock().is_ok(),
        "capture retained the mutex needed by CPU termination"
    );
    Ok(())
}

#[tokio::test]
async fn capture_transport_cancels_partial_writes_and_partial_receipts_on_cpu_stop() -> TestResult {
    for blocked in [Blocked::PartialWrite, Blocked::PartialReceipt] {
        stop_during(blocked, CpuStop::Exhausted).await?;
    }
    Ok(())
}
#[tokio::test]
async fn capture_transport_busy_retry_releases_child_mutex_for_cpu_termination() -> TestResult {
    stop_during(Blocked::BusyRetry, CpuStop::Exhausted).await
}
#[tokio::test]
async fn capture_transport_preserves_typed_accounting_failure() -> TestResult {
    stop_during(Blocked::PartialReceipt, CpuStop::AccountingLost).await
}
#[tokio::test]
async fn capture_transport_with_existing_stop_never_writes_a_request() -> TestResult {
    let (input, _peer) = tokio::io::duplex(4096);
    let (events, _events_peer) = tokio::io::duplex(4096);
    let written = Arc::new(AtomicUsize::new(0));
    let child = Mutex::new(Host {
        input: Some(Input {
            inner: input,
            written: Arc::clone(&written),
            first_write: None,
        }),
    });
    let mut events = BufReader::new(events);
    let (_sender, outcome) = watch::channel(Some(CpuStop::Exhausted));
    let budget = CaptureBudget::new(Some(outcome));
    let result = request(
        &child,
        &mut events,
        ID,
        REQUEST,
        &budget,
        Instant::now() + Duration::from_secs(90),
    )
    .await;
    let error = result.err().context("already stopped capture returned success")?;
    ensure!(
        error.downcast_ref::<CpuStop>() == Some(&CpuStop::Exhausted),
        "existing stop lost its type"
    );
    ensure!(
        written.load(Ordering::SeqCst) == 0 && child.try_lock().is_ok(),
        "already stopped capture touched or retained the child"
    );
    Ok(())
}
#[tokio::test]
async fn native_capture_transport_keeps_saved_receipt_and_request_wire() -> TestResult {
    let (input, mut peer) = tokio::io::duplex(4096);
    let (events, mut event_peer) = tokio::io::duplex(4096);
    event_peer
        .write_all(b"{\"state\":\"snapshot_saved\",\"id\":\"synthetic-capture\"}\n")
        .await?;
    let written = Arc::new(AtomicUsize::new(0));
    let child = Mutex::new(Host {
        input: Some(Input {
            inner: input,
            written: Arc::clone(&written),
            first_write: None,
        }),
    });
    let mut events = BufReader::new(events);
    request(
        &child,
        &mut events,
        ID,
        REQUEST,
        &CaptureBudget::new(None),
        Instant::now() + Duration::from_secs(90),
    )
    .await?;
    let mut bytes = vec![0; REQUEST.len()];
    peer.read_exact(&mut bytes).await?;
    ensure!(
        bytes == REQUEST && child.try_lock().is_ok(),
        "native request wire or lock lifecycle changed"
    );
    Ok(())
}
