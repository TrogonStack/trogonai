use std::future::pending;
use std::num::NonZeroU64;
use std::time::Duration;

use tokio::sync::oneshot;
use trogonai_harness_tool_roles::metered_engine;
use wasmtime::{Func, Instance, Module, Store};

use super::{HostedLimits, drive};

#[test]
fn zero_and_unrepresentable_timeouts_cannot_disable_the_deadline() {
    for timeout in [Duration::ZERO, Duration::MAX] {
        let limits = HostedLimits {
            timeout,
            ..HostedLimits::default()
        };
        assert_eq!(
            limits.deadline().expect_err("invalid timeout").to_string(),
            "invalid hosted guest timeout"
        );
    }
}

async fn spin(limits: HostedLimits) -> anyhow::Result<(anyhow::Error, u64)> {
    let engine = metered_engine()?;
    let module = Module::new(&engine, "(module (func $start (loop br 0)) (start $start))")?;
    let mut store = Store::new(&engine, ());
    limits.configure(&mut store)?;
    let error = drive(limits.deadline()?, async {
        Instance::new_async(&mut store, &module, &[]).await?;
        Ok(())
    })
    .await
    .expect_err("an infinite guest must be stopped during instantiation");
    Ok((error, store.get_fuel()?))
}

#[tokio::test]
async fn a_non_yielding_start_function_exhausts_its_fuel() -> anyhow::Result<()> {
    let limits = HostedLimits {
        fuel: NonZeroU64::new(10_000).expect("fuel"),
        ..HostedLimits::default()
    };
    let (error, remaining) = spin(limits).await?;
    assert_eq!(error.to_string(), "hosted guest fuel exhausted");
    assert_eq!(remaining, 0);
    Ok(())
}

#[tokio::test]
async fn a_non_yielding_start_function_observes_the_deadline_before_fuel_runs_out() -> anyhow::Result<()> {
    let limits = HostedLimits {
        timeout: Duration::from_millis(20),
        ..HostedLimits::default()
    };
    let (error, remaining) = spin(limits).await?;
    assert_eq!(error.to_string(), "hosted guest deadline exceeded");
    assert!(remaining > 0);
    Ok(())
}

#[tokio::test]
async fn a_blocked_host_callback_is_abandoned_at_the_deadline() -> anyhow::Result<()> {
    let engine = metered_engine()?;
    let module = Module::new(
        &engine,
        r#"(module (import "host" "wait" (func $wait)) (func $start call $wait) (start $start))"#,
    )?;
    let (sender, mut receiver) = oneshot::channel::<()>();
    let mut store = Store::new(&engine, Some(sender));
    let wait = Func::wrap_async(&mut store, |mut caller, ()| {
        let sender = caller.data_mut().take().expect("one callback");
        Box::new(async move {
            pending::<()>().await;
            drop(sender);
        })
    });
    let limits = HostedLimits {
        timeout: Duration::from_millis(50),
        ..HostedLimits::default()
    };
    limits.configure(&mut store)?;
    let error = drive(limits.deadline()?, async {
        Instance::new_async(&mut store, &module, &[wait.into()]).await?;
        Ok(())
    })
    .await
    .expect_err("a blocked callback must expire");
    assert_eq!(error.to_string(), "hosted guest deadline exceeded");
    assert!(store.data().is_none(), "the guest reached the callback");
    drop(store);
    assert_eq!(receiver.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    Ok(())
}
