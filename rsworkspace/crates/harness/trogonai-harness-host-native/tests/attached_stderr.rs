//! Native stderr stays complete, bounded, and owned by its attached process.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::time::{Duration, Instant};

use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_host::{Attached, Command, ExitStatus, ProcessAttach};
use trogonai_harness_host_native::NativeProcessAttach;

fn attach(script: &str) -> Attached {
    block_on(NativeProcessAttach.attach(Command::new("sh").arg("-c").arg(script))).expect("sh is on the machine")
}

#[test]
fn a_quick_failure_keeps_the_final_tail_for_secret_redaction() {
    let mut attached =
        attach("head -c 16384 /dev/zero >&2; printf '\\nfinal failure \x73k-abcdefghijklmnopqrstuvwx\\n' >&2; exit 3");
    assert!(block_on(attached.output.next()).is_none());
    let diagnostics = attached.process.diagnostics();
    assert!(diagnostics.stderr.omitted());
    let tail = diagnostics.stderr.tail();
    assert!(tail.ends_with(b"final failure \x73k-abcdefghijklmnopqrstuvwx\n"));
    let message = trogonai_harness_text::mask_secrets(std::str::from_utf8(&tail).unwrap());
    assert!(message.as_str().contains("final failure [redacted]"));
    assert!(!message.as_str().contains("abcdefghijklmnopqrstuvwx"));
    assert_eq!(block_on(attached.process.reap()), Some(ExitStatus::Code(3)));
}

#[test]
fn inherited_stderr_uses_one_budget_for_eof_and_repeated_reaps() {
    let mut attached = attach("sleep 30 >/dev/null & printf 'final failure\\n' >&2; exit 3");
    let started = Instant::now();
    assert!(block_on(attached.output.next()).is_none());
    let eof_elapsed = started.elapsed();
    let first_exit = block_on(attached.process.reap());
    let repeated_exit = block_on(attached.process.reap());
    let total_elapsed = started.elapsed();
    block_on(attached.process.terminate());
    assert_eq!(first_exit, Some(ExitStatus::Code(3)));
    assert_eq!(first_exit, repeated_exit);
    assert!(eof_elapsed >= Duration::from_millis(200));
    assert!(total_elapsed < Duration::from_secs(2));
    assert!(total_elapsed - eof_elapsed < Duration::from_millis(200));
}

#[test]
fn late_stderr_from_an_old_attachment_cannot_change_its_replacement() {
    let mut old = attach("printf 'old start\\n' >&2; exec 1>/dev/null; read trigger; printf 'old late\\n' >&2");
    assert!(block_on(old.output.next()).is_none());
    let mut replacement = attach("printf 'replacement failure\\n' >&2; exit 3");
    assert!(block_on(replacement.output.next()).is_none());
    assert_eq!(block_on(replacement.process.reap()), Some(ExitStatus::Code(3)));
    let replacement_diagnostics = replacement.process.diagnostics();
    block_on(old.process.write(b"release\n")).unwrap();
    assert_eq!(block_on(old.process.reap()), Some(ExitStatus::Code(0)));
    assert_eq!(replacement.process.diagnostics(), replacement_diagnostics);
    assert_eq!(replacement_diagnostics.stderr.head(), b"replacement failure\n");
}
