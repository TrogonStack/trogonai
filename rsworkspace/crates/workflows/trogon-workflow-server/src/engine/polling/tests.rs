use super::{Commands, Engine};
use crate::api::{SaveWorkflowRequest, StartRunRequest};
use anyhow::Result;
use std::{fs, path::Path, sync::Arc, time::Duration};
use tempfile::tempdir;
use tokio::time::{sleep, timeout};

fn engine(root: &Path, scripts: &[(&str, &str)]) -> Result<Arc<Engine>> {
    let commands: Commands = scripts
        .iter()
        .map(|&(name, script)| {
            (
                name.to_owned(),
                vec!["/bin/sh".into(), "-c".into(), format!("/bin/cat >/dev/null\n{script}")],
            )
        })
        .collect();
    let engine = Engine::open(root, "tenant", serde_json::from_str("{}")?, "/bin/false".into(), None)?;
    Ok(Arc::new(engine.with_commands(commands)?))
}

fn start(engine: &Engine, name: &str) -> Result<String> {
    let workflow = engine.catalog.save(
        "owner",
        SaveWorkflowRequest {
            name: name.into(),
            recipe: format!(
                "name: {name}\nsteps:\n  - {{type: watch, id: poll, handler: command, config: {{command: {name}}}}}"
            ),
            ..Default::default()
        },
    )?;
    let run = engine.catalog.start(
        "operator",
        StartRunRequest {
            name: name.into(),
            revision: workflow.revision,
            request_id: name.into(),
            inputs_json: "{}".into(),
            ..Default::default()
        },
    )?;
    assert!(engine.tick()?);
    assert_eq!(engine.catalog.read(&run.id)?.status, "waiting");
    Ok(run.id)
}

#[tokio::test]
async fn slow_watch_does_not_block_newly_due_watches_or_overlap_itself() -> Result<()> {
    let root = tempdir()?;
    let engine = engine(
        root.path(),
        &[
            ("slow", "echo started >> calls; exec /bin/sleep 10"),
            (
                "fast",
                r#"printf '{"outcome":"terminal-state","cursor":"done","payload":"ready"}'"#,
            ),
        ],
    )?;
    let slow = start(&engine, "slow")?;
    let calls = engine.catalog.home.join("watch/calls");
    let check = async {
        while !calls.exists() {
            sleep(Duration::from_millis(20)).await;
        }
        engine
            .catalog
            .lock()?
            .execute("UPDATE polls SET due=0 WHERE run=?1", [&slow])?;
        let fast = start(&engine, "fast")?;
        while !engine.tick()? {
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(engine.catalog.read(&fast)?.output, "ready");
        assert_eq!(fs::read_to_string(calls)?, "started\n");
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = engine.poll_watches() => result,
        result = timeout(Duration::from_secs(4), check) => result.expect("fast watch blocked by slow command"),
    }
}

#[tokio::test]
async fn failed_command_releases_descendants_after_child_exit() -> Result<()> {
    use std::{
        io::{ErrorKind, Read},
        os::unix::fs::OpenOptionsExt,
    };

    for exit in ["exit 1", "echo invalid-json"] {
        let root = tempdir()?;
        let script = format!("exec 3>helper; printf ready >&3; /bin/sleep 6 >&3 &\n{exit}");
        let engine = engine(root.path(), &[("broken", &script)])?;
        let path = engine.catalog.home.join("watch/helper");
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600))?;
        let mut reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(path)?;
        let run = start(&engine, "broken")?;
        assert!(engine.poll_once().await?);
        assert!(!engine.catalog.read(&run)?.error.is_empty());
        let mut message = String::new();
        timeout(Duration::from_secs(2), async {
            loop {
                match reader.read_to_string(&mut message) {
                    Ok(_) => break Ok::<_, std::io::Error>(()),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => sleep(Duration::from_millis(20)).await,
                    Err(error) => return Err(error),
                }
            }
        })
        .await
        .expect("failed command left a helper holding the pipe open")?;
        assert_eq!(message, "ready");
    }
    Ok(())
}
