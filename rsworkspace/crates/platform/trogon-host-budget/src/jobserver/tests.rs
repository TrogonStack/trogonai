use super::*;
use std::path::Path;

/// Yields each scripted result in turn, then reports an empty pipe.
struct Script(Vec<std::io::Result<usize>>);

impl Read for Script {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        if self.0.is_empty() {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.0.remove(0)
    }
}

#[test]
fn an_interrupted_drain_keeps_reading_until_the_pipe_is_empty() {
    let mut pipe = Script(vec![Ok(3), Err(ErrorKind::Interrupted.into()), Ok(2)]);
    drain(&mut pipe).unwrap();
    assert!(pipe.0.is_empty(), "stopped with tokens still queued");
}

#[test]
fn a_failed_drain_is_reported_so_refill_writes_nothing() {
    let mut pipe = Script(vec![Ok(1), Err(ErrorKind::PermissionDenied.into()), Ok(4)]);
    assert!(drain(&mut pipe).is_err());
}

fn take(path: &Path) -> Option<u8> {
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap();
    let mut b = [0u8];
    matches!(f.read(&mut b), Ok(1)).then_some(b[0])
}

#[test]
fn running_leases_hold_their_implicit_slot_out_of_the_pool() {
    let mut pool = Pool::new(3).unwrap();
    pool.lease_started();
    pool.lease_started();
    if cfg!(target_os = "linux") {
        assert_eq!(pool.free(), Some(1));
    }
    assert_eq!(take(&pool.path), Some(b'+'));
    assert_eq!(take(&pool.path), None, "two leases + one token = three jobs");
    pool.lease_ended();
    assert_eq!(take(&pool.path), Some(b'+'), "an ended lease gave its slot back");
}

#[test]
fn a_grant_with_no_free_token_collects_it_when_one_returns() {
    let mut pool = Pool::new(1).unwrap();
    let client = take(&pool.path);
    assert!(client.is_some());
    pool.lease_started();
    assert_eq!(pool.debt(), 1);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&pool.path)
        .unwrap()
        .write_all(b"+")
        .unwrap();
    pool.collect();
    assert_eq!(pool.debt(), 0);
    assert_eq!(take(&pool.path), None);
}

#[test]
fn an_idle_refill_restores_tokens_a_killed_build_kept() {
    let mut pool = Pool::new(2).unwrap();
    assert!(take(&pool.path).is_some()); // a build took one and was killed
    pool.refill();
    assert!(take(&pool.path).is_some());
    assert!(take(&pool.path).is_some());
    assert_eq!(take(&pool.path), None, "refill must not mint extra tokens");
}

#[test]
fn makeflags_use_the_fifo_form() {
    let pool = Pool::new(1).unwrap();
    assert_eq!(
        pool.makeflags(),
        format!("-j --jobserver-auth=fifo:{}", pool.path.display())
    );
}
