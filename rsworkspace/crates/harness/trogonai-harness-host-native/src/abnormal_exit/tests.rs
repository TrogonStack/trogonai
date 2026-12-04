use super::*;

#[test]
fn handlers_install_and_uninstall_without_leaving_a_thread_running() {
    let mut handlers = NativeAbnormalExitHandlers::new();
    handlers
        .install("\n")
        .expect("SIGTERM and SIGHUP are registrable on unix builds");
    handlers.uninstall().expect("uninstall joins the watcher");
    handlers.install("\n").expect("reinstall is idempotent");
    handlers.uninstall().expect("second uninstall succeeds");
}
