use super::*;

#[derive(Default)]
struct PausedProgress {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    elicit_count: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl McpCallbacks for PausedProgress {
    async fn progress(&self, _: u64, _: mcp::ProgressEvent) -> Result<(), mcp::McpError> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(())
    }

    async fn elicit(&self, _: u64, _: mcp::ElicitationRequest) -> Result<mcp::ElicitationResponse, mcp::McpError> {
        self.elicit_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(mcp::ElicitationResponse::Accept(Some("{}".to_owned())))
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn dropping_a_public_mcp_call_disposes_abandoned_guest_work() -> anyhow::Result<()> {
    let callbacks = Arc::new(PausedProgress::default());
    let mut abandoned = McpServerComponent::load(
        &engine()?,
        role_artifact("mcp-server"),
        RoleLimits::default(),
        CancelToken::new(),
        grants(),
        callbacks.clone(),
    )
    .await?;
    abandoned
        .initialize(mcp::InitializeRequest {
            protocol: mcp::Protocol::Modern,
            client_name: "drop-acceptance".to_owned(),
            client_version: "1".to_owned(),
        })
        .await?;
    abandoned.list_tools().await?;

    let mut call = Box::pin(abandoned.call_tool(call("elicit")));
    tokio::time::timeout(crate::support::HANG_GUARD, async {
        tokio::select! {
            () = callbacks.entered.notified() => Ok(()),
            result = &mut call => anyhow::bail!("call must reach the paused callback: {result:?}"),
        }
    })
    .await??;
    drop(call);

    assert_eq!(
        abandoned.ownership(),
        (0, 0, 0),
        "dropping the public operation must retire its guest callback authority"
    );
    callbacks.release.notify_one();
    assert!(
        abandoned.list_tools().await.is_err(),
        "a store with abandoned guest work must refuse reuse"
    );
    assert_eq!(
        callbacks.elicit_count.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "abandoned guest work must not enter later callbacks"
    );

    let mut control = server(
        grants(),
        RoleLimits::default(),
        Arc::new(Callbacks::default()),
        CancelToken::new(),
    )
    .await?;
    assert!(matches!(
        control.call_tool(super::call("echo")).await?,
        McpOutcome::Settled(_)
    ));
    control.shutdown().await?;
    Ok(())
}

struct WorkerWake(tokio::sync::Notify);

impl std::task::Wake for WorkerWake {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notify_one();
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn dropping_a_canonical_hook_dispatch_retires_its_parked_guest() -> anyhow::Result<()> {
    let runtime = hooks(vec![first_hook().await?])?;
    let control = hooks(vec![first_hook().await?])?;
    let mut parked = Box::pin(runtime.run_pre_tool_use(guard("park")));
    let wake = Arc::new(WorkerWake(tokio::sync::Notify::new()));
    let waker = std::task::Waker::from(wake.clone());
    let mut context = std::task::Context::from_waker(&waker);
    assert!(std::future::Future::poll(parked.as_mut(), &mut context).is_pending());
    tokio::time::timeout(crate::support::HANG_GUARD, wake.0.notified()).await?;
    assert!(std::future::Future::poll(parked.as_mut(), &mut context).is_pending());
    drop(parked);
    match tokio::time::timeout(crate::support::HANG_GUARD, runtime.run_pre_tool_use(guard("probe"))).await? {
        Err(native_hook::MutationDispatchError::HandlerFailed { message, .. }) => {
            assert_eq!(message, "hook instance failed previously");
        }
        Ok(native_hook::PreToolUseAction::Block { reason }) => {
            assert_ne!(
                reason, "park did not enter",
                "guest entry marker was not reached; not an intended RED"
            );
            assert_eq!(reason, "abandoned guest call survived", "unexpected fixture result");
            panic!("a dropped canonical hook dispatch must retire its parked guest");
        }
        other => anyhow::bail!("retired hook must refuse reuse: {other:?}"),
    }
    assert!(matches!(
        control.run_pre_tool_use(guard("probe")).await?,
        native_hook::PreToolUseAction::Block { reason } if reason == "park did not enter"
    ));
    assert!(matches!(
        control.run_pre_tool_use(guard("read_file")).await?,
        native_hook::PreToolUseAction::Rewrite { .. }
    ));
    Ok(())
}

async fn initial_provider_cancellation(trigger: &str) -> anyhow::Result<()> {
    let component = provider(
        lease(),
        CancelToken::new(),
        RoleLimits {
            timeout: Duration::from_secs(2),
            ..RoleLimits::default()
        },
    )?;
    let started = std::time::Instant::now();
    let mut stream = component.stream_request(request(trigger))?;
    let terminal = tokio::time::timeout(crate::support::HANG_GUARD, stream.next()).await?;
    assert!(
        matches!(
            &terminal,
            Some(Err(trogonai_harness_contracts::ProviderError::Cancelled))
        ),
        "invocation cancellation before export return must remain typed ({trigger}): {terminal:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "invocation cancellation must complete before the unchanged two-second role deadline"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await?
            .is_none()
    );
    assert_eq!(component.active_invocations(), 0);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_guest_request_cancel_before_stream_releases_the_call_owner() -> anyhow::Result<()> {
    initial_provider_cancellation("cancel-before-stream").await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_guest_context_drop_before_stream_releases_the_call_owner() -> anyhow::Result<()> {
    initial_provider_cancellation("drop-before-stream").await
}
