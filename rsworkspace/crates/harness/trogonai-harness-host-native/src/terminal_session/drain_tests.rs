use futures_executor::block_on;
use futures_util::{FutureExt as _, StreamExt as _};

use super::tests::RootSelectorProbe;
use super::*;

#[test]
fn the_reader_drains_output_while_the_owner_holds_the_child_lock() {
    let probe = RootSelectorProbe::new();
    let launch = TerminalLaunch::bare(
        trogonai_harness_host::Command::new("/bin/sh")
            .arg("-c")
            .arg("read -r command && printf DRAINED")
            .with_only(std::collections::BTreeMap::new()),
        TerminalSize::new(24, 80),
    );
    let mut handle = block_on(NativeTerminalSessions::new().open(launch)).expect("open the terminal");
    let mut events = handle.events().expect("the terminal has an event stream");
    let child = probe.child();
    let owner = child.lock().expect("hold the child during output");
    thread::sleep(NONBLOCKING_READ_RETRY * 20);
    block_on(handle.write(b"go\n")).expect("release the command");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut output = Vec::new();
    while Instant::now() < deadline && !output.windows(b"DRAINED".len()).any(|bytes| bytes == b"DRAINED") {
        match events.next().now_or_never() {
            Some(Some(Ok(TerminalEvent::Output(bytes)))) => output.extend(bytes),
            Some(Some(Ok(TerminalEvent::Lifecycle(_)))) => continue,
            None => thread::sleep(NONBLOCKING_READ_RETRY),
            _ => break,
        }
    }
    drop(owner);
    block_on(handle.close(Duration::from_millis(100)));
    assert!(
        output.windows(b"DRAINED".len()).any(|bytes| bytes == b"DRAINED"),
        "{output:?}"
    );
}
