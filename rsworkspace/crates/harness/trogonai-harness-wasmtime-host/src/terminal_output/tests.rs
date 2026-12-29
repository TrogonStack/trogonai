use super::*;
use futures_util::future::poll_fn;
use tokio::sync::oneshot;

#[tokio::test]
async fn dropping_a_live_reader_releases_the_unfinished_command() {
    let (guard, mut released) = oneshot::channel::<()>();
    let mut output = CommandOutput::new(
        u64::MAX,
        Box::pin(async move {
            let mut live = capture().expect("terminal capture");
            live.write(&PipelineStream::Stdout, b"before exit").await.unwrap();
            std::future::pending::<()>().await;
            drop(guard);
            Err(ToolError::Failed)
        }),
    );
    let first = poll_fn(|cx| output.poll_event(cx)).await;
    assert!(matches!(first, Some(Ok(CommandEvent::Stdout(bytes))) if bytes == b"before exit"));
    assert!(matches!(released.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    drop(output);
    assert!(matches!(released.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
    assert!(capture().is_none());
}

#[tokio::test]
async fn output_is_bounded_and_precedes_the_single_final_reply() {
    let mut output = CommandOutput::new(
        u64::MAX,
        Box::pin(async {
            let mut live = capture().expect("terminal capture");
            live.write(&PipelineStream::Stderr, &vec![42; 100_000]).await.unwrap();
            Err(ToolError::Deadline)
        }),
    );
    let mut bytes = 0;
    let mut truncated = 0;
    loop {
        match poll_fn(|cx| output.poll_event(cx)).await {
            Some(Ok(CommandEvent::Stderr(chunk))) => bytes += chunk.len(),
            Some(Ok(CommandEvent::Truncated)) => truncated += 1,
            Some(Err(ToolError::Deadline)) => break,
            _ => panic!("expected stderr followed by a deadline"),
        }
    }
    assert_eq!(bytes, 64 * 1024);
    assert_eq!(truncated, 1);
    assert!(poll_fn(|cx| output.poll_event(cx)).await.is_none());
}

#[tokio::test]
async fn the_requested_limit_applies_across_both_streams() {
    let mut output = CommandOutput::new(
        4,
        Box::pin(async {
            let mut live = capture().unwrap();
            live.write(&PipelineStream::Stdout, b"abc").await.unwrap();
            live.write(&PipelineStream::Stderr, b"def").await.unwrap();
            live.write(&PipelineStream::Stdout, b"ignored").await.unwrap();
            Err(ToolError::Failed)
        }),
    );
    assert!(
        matches!(poll_fn(|cx| output.poll_event(cx)).await, Some(Ok(CommandEvent::Stdout(bytes))) if bytes == b"abc")
    );
    assert!(
        matches!(poll_fn(|cx| output.poll_event(cx)).await, Some(Ok(CommandEvent::Stderr(bytes))) if bytes == b"d")
    );
    assert!(matches!(
        poll_fn(|cx| output.poll_event(cx)).await,
        Some(Ok(CommandEvent::Truncated))
    ));
    assert!(matches!(
        poll_fn(|cx| output.poll_event(cx)).await,
        Some(Err(ToolError::Failed))
    ));
}
