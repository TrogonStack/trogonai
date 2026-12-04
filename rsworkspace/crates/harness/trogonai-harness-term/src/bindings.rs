use wit_bindgen::rt::async_support::FutureReader;

wit_bindgen::generate!({
    path: "../../../wit",
    world: "terminal",
    generate_all,
});

pub fn finished_body_future() -> FutureReader<Result<(), wasi::http::types::ErrorCode>> {
    let (_writer, reader) = wit_future::new(|| Ok(()));
    reader
}

pub fn empty_trailers_future() -> FutureReader<Result<Option<wasi::http::types::Trailers>, wasi::http::types::ErrorCode>>
{
    let (_writer, reader) = wit_future::new(|| Ok(None));
    reader
}
pub struct Component;

impl exports::trogonstack::trogonai::terminal_lifecycle::Guest for Component {
    async fn initialize(
        options: exports::trogonstack::trogonai::terminal_lifecycle::Initialization,
    ) -> Result<(), exports::trogonstack::trogonai::terminal_lifecycle::TerminalRunError> {
        super::initialize(options)
    }

    async fn run() -> Result<(), exports::trogonstack::trogonai::terminal_lifecycle::TerminalRunError> {
        super::run().await
    }

    async fn shutdown() -> Result<(), exports::trogonstack::trogonai::terminal_lifecycle::TerminalRunError> {
        super::shutdown()
    }
}

export!(Component);
