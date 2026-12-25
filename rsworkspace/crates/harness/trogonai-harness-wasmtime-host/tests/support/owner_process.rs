use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use trogonai_harness_host::CancelToken;
use trogonai_harness_wasmtime_host::engine;
use trogonai_harness_wasmtime_host::process_service::bindings::trogonstack::trogonai_tool::{
    execution_values as values,
    process::{HostRunningCommand, HostRunningCommandWithStore, HostWithStore},
};
use trogonai_harness_wasmtime_host::process_service::{
    HostEnvironment, ProcessAdmission, ProcessGrant, ProcessLimits, ProcessService,
};
use wasmtime::component::{HasSelf, Resource};

type P = HasSelf<ProcessService>;
const WAIT: Duration = crate::support::HANG_GUARD;
const FLOOD: &str =
    "dd if=/dev/zero bs=65536 count=4 2>/dev/null; printf ready > ready; while :; do printf 'more-output'; done";

struct Root(PathBuf);

static NEXT_ROOT_ORDINAL: AtomicU64 = AtomicU64::new(0);

impl Root {
    fn new() -> std::io::Result<Self> {
        Self::new_with_stamp(
            &std::env::temp_dir(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
        )
    }

    fn new_with_stamp(parent: &Path, stamp: u128) -> std::io::Result<Self> {
        let ordinal = NEXT_ROOT_ORDINAL.fetch_add(1, Ordering::Relaxed);
        Self::new_at(parent, stamp, ordinal)
    }

    fn new_at(parent: &Path, stamp: u128, ordinal: u64) -> std::io::Result<Self> {
        let path = Self::path_for(parent, stamp, ordinal);
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn path_for(parent: &Path, stamp: u128, ordinal: u64) -> PathBuf {
        parent.join(format!(
            "trogonai-owner-process-{}-{stamp}-{ordinal}",
            std::process::id(),
        ))
    }

    fn service(&self) -> std::io::Result<ProcessService> {
        let admission = ProcessAdmission {
            environment: HostEnvironment::default(),
            limits: ProcessLimits {
                concurrent: 1,
                output_bytes: 64,
                wall_time: Duration::from_secs(60),
                input_bytes: 64,
            },
        };
        Ok(
            ProcessService::admitted(ProcessGrant::new(&self.0, &admission)?).with_authorizer(|request| {
                request.program == "/bin/sh"
                    && request.args.len() == 2
                    && request.args[0] == "-c"
                    && request.cwd.is_none()
                    && request.env.is_empty()
            }),
        )
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove owned process fixture");
    }
}

#[test]
fn failed_fixture_creation_preserves_an_existing_directory() {
    let parent = Root::new().expect("test parent");
    let stamp = 7;
    let existing = Root::path_for(&parent.0, stamp, 0);
    std::fs::create_dir(&existing).expect("existing fixture");
    let marker = existing.join("marker");
    std::fs::write(&marker, b"owned").expect("fixture marker");

    let error = match Root::new_at(&parent.0, stamp, 0) {
        Ok(_) => panic!("duplicate fixture path unexpectedly succeeded"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    let marker_contents = std::fs::read(&marker);
    drop(parent);
    assert_eq!(marker_contents.expect("existing marker"), b"owned");
}

#[test]
fn fixed_stamps_allocate_distinct_roots() {
    let parent = Root::new().expect("test parent");
    let first = Root::new_with_stamp(&parent.0, 7).expect("first fixture");
    let second = Root::new_with_stamp(&parent.0, 7).expect("second fixture");
    assert_ne!(first.0, second.0);
    assert!(first.0.is_dir());
    assert!(second.0.is_dir());
    drop(first);
    drop(second);
    drop(parent);
}

fn command(script: &str) -> values::Command {
    values::Command {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        cwd: None,
        env: Vec::new(),
        parent_environment: values::ParentEnvironment::Cleared,
        stdin: None,
        timeout_millis: None,
    }
}

#[tokio::test]
async fn backpressured_process_cancellation_reaps_pumps_and_returns_admission_permits() -> anyhow::Result<()> {
    let root = Root::new()?;
    let engine = engine()?;
    let mut unrelated = wasmtime::Store::new(&engine, root.service()?);
    let control = unrelated
        .run_concurrent(async |accessor| P::start(accessor, command("exec /bin/sleep 60")).await.unwrap())
        .await?;
    let control_settle = unrelated.data().settle();
    for cycle in 0..24 {
        let cancel = CancelToken::new();
        let mut store = wasmtime::Store::new(&engine, root.service()?.with_cancellation(cancel.clone()));
        let settle = store.data().settle();
        let running = store
            .run_concurrent(async |accessor| {
                let running = P::start(accessor, command(FLOOD)).await.unwrap();
                assert!(matches!(
                    P::start(accessor, command("true")).await,
                    Err(values::ExecutionError::Denied)
                ));
                running
            })
            .await?;
        let mut output = store
            .run_concurrent(async |accessor| {
                accessor
                    .with(|access| P::events(access, Resource::new_borrow(running.rep())))
                    .unwrap()
            })
            .await?;
        tokio::time::timeout(WAIT, async {
            while std::fs::read(root.0.join("ready")).ok().as_deref() != Some(b"ready") {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        // The marker follows 256 KiB of writes, while the guest has read no events.
        assert_eq!(store.data().held(), 1);
        match cycle % 3 {
            0 => HostRunningCommand::cancel(store.data_mut(), Resource::new_borrow(running.rep())),
            1 => cancel.cancel(),
            _ => {
                HostRunningCommand::drop(store.data_mut(), Resource::new_own(running.rep()))?;
            }
        }
        tokio::time::timeout(WAIT, settle.wait()).await?;
        output.close(&mut store)?;
        HostRunningCommand::drop(store.data_mut(), running)?;
        assert_eq!(store.data().held(), 0);
        store.data_mut().set_cancellation(CancelToken::new());
        // A successful second admission on the same service is the returned-permit oracle.
        let fresh = store
            .run_concurrent(async |accessor| {
                let fresh = P::start(accessor, command("printf recovered")).await.unwrap();
                assert!(matches!(
                    P::wait(accessor, Resource::new_borrow(fresh.rep())).await,
                    Ok(values::ExitStatus::Code(0))
                ));
                fresh
            })
            .await?;
        tokio::time::timeout(WAIT, settle.wait()).await?;
        HostRunningCommand::drop(store.data_mut(), fresh)?;
        assert_eq!(store.data().held(), 0);
        assert_eq!(unrelated.data().held(), 1);
        assert!(
            tokio::time::timeout(Duration::ZERO, control_settle.wait())
                .await
                .is_err()
        );
        std::fs::remove_file(root.0.join("ready"))?;
    }
    HostRunningCommand::drop(unrelated.data_mut(), control)?;
    tokio::time::timeout(WAIT, control_settle.wait()).await?;
    Ok(())
}

#[tokio::test]
async fn dropping_a_process_store_with_unread_output_settles_its_owned_child() -> anyhow::Result<()> {
    let root = Root::new()?;
    let engine = engine()?;
    for _ in 0..24 {
        let mut store = wasmtime::Store::new(&engine, root.service()?);
        let settle = store.data().settle();
        store
            .run_concurrent(async |accessor| {
                P::start(accessor, command(FLOOD)).await.unwrap();
            })
            .await?;
        tokio::time::timeout(WAIT, async {
            while std::fs::read(root.0.join("ready")).ok().as_deref() != Some(b"ready") {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        drop(store);
        tokio::time::timeout(WAIT, settle.wait()).await?;
        std::fs::remove_file(root.0.join("ready"))?;
    }
    Ok(())
}

#[tokio::test]
async fn native_spawn_errors_return_the_process_permit_without_registering_a_child() -> anyhow::Result<()> {
    let root = Root::new()?;
    let missing = root.0.join("never-created").to_string_lossy().into_owned();
    let permitted = missing.clone();
    let service = root.service()?.with_authorizer(move |request| {
        request.cwd.is_none()
            && request.env.is_empty()
            && ((request.program == permitted && request.args.is_empty())
                || (request.program == "/bin/sh" && request.args == ["-c", "true"]))
    });
    let mut store = wasmtime::Store::new(&engine()?, service);
    let settle = store.data().settle();
    for _ in 0..24 {
        store
            .run_concurrent(async |accessor| {
                let mut unavailable = command("");
                unavailable.program.clone_from(&missing);
                unavailable.args.clear();
                assert!(matches!(
                    P::start(accessor, unavailable).await,
                    Err(values::ExecutionError::NotFound)
                ));
            })
            .await?;
        assert_eq!(store.data().held(), 0);
        tokio::time::timeout(WAIT, settle.wait()).await?;
        let fresh = store
            .run_concurrent(async |accessor| {
                let fresh = P::start(accessor, command("true")).await.unwrap();
                assert!(matches!(
                    P::wait(accessor, Resource::new_borrow(fresh.rep())).await,
                    Ok(values::ExitStatus::Code(0))
                ));
                fresh
            })
            .await?;
        tokio::time::timeout(WAIT, settle.wait()).await?;
        HostRunningCommand::drop(store.data_mut(), fresh)?;
    }
    assert_eq!(store.data().held(), 0);
    Ok(())
}
