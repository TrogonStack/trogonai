use wit_bindgen::rt::async_support::{StreamReader, StreamWriter, stream_new};

wit_bindgen::generate!({
    path: "../../../wit",
    world: "hosted-acp",
    generate_all,
});

pub(crate) fn byte_stream() -> (StreamWriter<u8>, StreamReader<u8>) {
    // SAFETY: the vtable is generated for the exact `stream<u8>` payload.
    unsafe { stream_new(<u8 as wit_stream::StreamPayload>::VTABLE) }
}

pub(crate) struct Component;

export!(Component);
