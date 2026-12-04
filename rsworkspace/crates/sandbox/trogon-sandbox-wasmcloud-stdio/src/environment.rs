use crate::bindings::Component;
use crate::bindings::exports::wasi::cli::environment::Guest;
use crate::bindings::wasi::cli::environment as host;
use crate::env_filter::guest_environment;

/// The guest's `wasi:cli/environment`: the host's, minus the run token.
impl Guest for Component {
    fn get_environment() -> Vec<(String, String)> {
        guest_environment(host::get_environment())
    }

    fn get_arguments() -> Vec<String> {
        host::get_arguments()
    }

    fn get_initial_cwd() -> Option<String> {
        host::get_initial_cwd()
    }
}
