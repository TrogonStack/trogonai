use wit_bindgen::rt::async_support::{FutureReader, StreamReader, StreamWriter, future_new, stream_new};

#[cfg(not(feature = "embed"))]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "core",
    generate_all,
    pub_export_macro: true,
});

#[cfg(all(feature = "embed", not(feature = "durable-worker"), not(feature = "skills-embed")))]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "embed",
    generate_all,
    pub_export_macro: true,
});

#[cfg(all(feature = "skills-embed", not(feature = "durable-worker")))]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "skills-embed",
    generate_all,
    pub_export_macro: true,
});

#[cfg(all(feature = "durable-worker", not(feature = "durable-bound-worker")))]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "durable-embed",
    generate_all,
});

#[cfg(feature = "durable-bound-worker")]
wit_bindgen::generate!({
    path: "../../../wit",
    world: "durable-bound-embed",
    generate_all,
});

#[cfg(feature = "embed")]
pub fn event_stream() -> (
    StreamWriter<exports::trogonstack::trogonai::agent::SessionEvent>,
    StreamReader<exports::trogonstack::trogonai::agent::SessionEvent>,
) {
    wit_stream::new()
}

pub fn byte_stream() -> (StreamWriter<u8>, StreamReader<u8>) {
    // SAFETY: the vtable is generated for the exact `stream<u8>` payload.
    unsafe { stream_new(<u8 as wit_stream::StreamPayload>::VTABLE) }
}

pub fn finished_body_future() -> FutureReader<Result<(), wasi::http::types::ErrorCode>> {
    fn default() -> Result<(), wasi::http::types::ErrorCode> {
        Ok(())
    }
    // SAFETY: the vtable is generated for this exact future payload.
    let (_writer, reader) = unsafe {
        future_new(
            default,
            <Result<(), wasi::http::types::ErrorCode> as wit_future::FuturePayload>::VTABLE,
        )
    };
    reader
}

pub fn empty_trailers_future() -> FutureReader<Result<Option<wasi::http::types::Trailers>, wasi::http::types::ErrorCode>>
{
    fn default() -> Result<Option<wasi::http::types::Trailers>, wasi::http::types::ErrorCode> {
        Ok(None)
    }
    // SAFETY: the vtable is generated for this exact future payload.
    let (_writer, reader) = unsafe {
        future_new(
                default,
                <Result<
                    Option<wasi::http::types::Trailers>,
                    wasi::http::types::ErrorCode,
                > as wit_future::FuturePayload>::VTABLE,
            )
    };
    reader
}

pub struct Component;

impl exports::trogonstack::trogonai::core_lifecycle::Guest for Component {
    async fn initialize(
        options: exports::trogonstack::trogonai::core_lifecycle::Initialization,
    ) -> Result<(), exports::trogonstack::trogonai::core_lifecycle::LifecycleError> {
        super::initialize(options.configuration)
            .await
            .map_err(super::map_lifecycle_error)
    }

    async fn run() -> Result<(), exports::trogonstack::trogonai::core_lifecycle::LifecycleError> {
        super::run().await.map_err(super::map_lifecycle_error)
    }

    async fn shutdown() -> Result<(), exports::trogonstack::trogonai::core_lifecycle::LifecycleError> {
        super::shutdown().map_err(super::map_lifecycle_error)
    }
}

#[cfg(feature = "export-entrypoints")]
export!(Component);
