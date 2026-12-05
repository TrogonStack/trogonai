use super::*;

fn os(s: &str) -> std::ffi::OsString {
    s.into()
}

#[test]
fn bridge_invocation_is_recognised_by_its_first_argument() -> Result<(), Box<dyn std::error::Error>> {
    assert!(is_bridge_invocation(&[os("worker"), os("--port-bridge"), os("80")]));
    assert!(!is_bridge_invocation(&[os("worker"), os("--relay")]));
    assert!(!is_bridge_invocation(&[os("worker")]));
    Ok(())
}

#[test]
fn the_parent_is_read_past_a_command_name_with_parentheses() -> Result<(), Box<dyn std::error::Error>> {
    let me = std::process::id();
    assert_eq!(
        ProcessDirectory::open(me)?.identity.parent,
        std::os::unix::process::parent_id()
    );
    Ok(())
}

#[test]
fn a_process_in_the_workers_own_namespace_is_not_a_lease() -> Result<(), Box<dyn std::error::Error>> {
    let err = NamespaceConnector::open(std::process::id())
        .err()
        .ok_or("connected to a foreign process")?;
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    Ok(())
}

#[test]
fn a_bridge_without_a_port_is_a_usage_error() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(run_bridge(&[os("worker"), os("--port-bridge")]), 2);
    assert_eq!(run_bridge(&[os("worker"), os("--port-bridge"), os("x")]), 2);
    Ok(())
}

fn spawn_sh(script: &str) -> Result<Child, Box<dyn std::error::Error>> {
    Ok(Command::new("sh").arg("-c").arg(script).spawn()?)
}

#[tokio::test]
async fn a_dropped_helper_is_left_to_finish_before_it_is_killed() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::TempDir::new()?;
    let marker = directory.path().join("finished");
    let child = spawn_sh(&format!("sleep 0.3; touch {}", marker.display()))?;
    drop(ReapedChild::new(child, std::time::Duration::from_secs(10)));
    for _ in 0..100 {
        if marker.exists() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err("the helper was killed before it finished".into())
}

#[tokio::test]
async fn a_dropped_helper_that_never_exits_is_killed_after_the_grace() -> Result<(), Box<dyn std::error::Error>> {
    let child = spawn_sh("exec sleep 60")?;
    let pid = child.id().ok_or("the helper has no pid")? as libc::pid_t;
    drop(ReapedChild::new(child, std::time::Duration::from_millis(100)));
    for _ in 0..100 {
        // SAFETY: signal 0 only probes whether the process exists.
        let gone = unsafe { libc::kill(pid, 0) } == -1;
        if gone {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err("the helper outlived its grace".into())
}
