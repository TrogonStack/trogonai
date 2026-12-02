//! A `wasi:cli/run` guest that pushes the host's limits, for the wasmCloud sandbox tests.
//!
//! `GUEST_MODE` picks the behavior and `GUEST_BYTES` the output size (default 1 MiB):
//! - `nowait` (default): write the payload to stdout and finish.
//! - `detach`: write the payload from a detached task.
//! - `both`: write the payload to stderr and stdout from detached tasks.
//! - `mem`: grow memory 1 MiB at a time up to 512 MiB, failing when the memory cap says no.
//! - `spin`: spin forever.
//! - `spin8`: spin for 8 seconds of monotonic time.
//! - `egress`: send an HTTPS request, which a deny-only host must refuse.

#![deny(unsafe_code)]

#[allow(unsafe_code, reason = "wit-bindgen generates the canonical ABI glue")]
mod bindings;

use std::hint::black_box;

use bindings::wasi::cli::{environment, stderr, stdout};
use bindings::wasi::clocks::monotonic_clock;
use bindings::wasi::http::types::{Fields, Method, Request, Scheme};
use bindings::{Component, wit_future, wit_stream};

const DEFAULT_BYTES: usize = 1 << 20;
const MEM_LIMIT_MIB: usize = 512;
const SPIN_NANOS: u64 = 8_000_000_000;

fn variable(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
}

fn payload(len: usize) -> Vec<u8> {
    let mut data = vec![b'a'; len.saturating_sub(5)];
    data.extend_from_slice(b"TAIL\n");
    data
}

/// Writes without awaiting the stream's completion future, the way a `wasip3` helper does.
async fn write(to_stderr: bool, data: Vec<u8>, detach: bool) {
    let (mut writer, reader) = wit_stream::new();
    let _done = if to_stderr {
        stderr::write_via_stream(reader)
    } else {
        stdout::write_via_stream(reader)
    };
    let feed = async move {
        let _rest = writer.write_all(data).await;
        drop(writer);
    };
    if detach {
        wit_bindgen::rt::async_support::spawn_local(feed);
    } else {
        feed.await;
    }
}

async fn say(text: String) {
    write(false, text.into_bytes(), false).await;
}

async fn egress() -> Result<String, String> {
    let headers =
        Fields::from_list(&[("user-agent".to_owned(), b"sandbox-test".to_vec())]).map_err(|e| format!("{e:?}"))?;
    let (_trailers_writer, trailers) = wit_future::new(|| Ok(None));
    let (request, _completion) = Request::new(headers, None, trailers, None);
    let _ = request.set_method(&Method::Get);
    let _ = request.set_scheme(Some(&Scheme::Https));
    let _ = request.set_authority(Some("example.com"));
    let _ = request.set_path_with_query(Some("/"));
    match bindings::wasi::http::client::send(request).await {
        Ok(response) => Ok(format!("status={}", response.get_status_code())),
        Err(error) => Err(format!("{error:?}")),
    }
}

async fn grow() -> Result<(), ()> {
    let mut held: Vec<Vec<u8>> = Vec::new();
    for mib in 1..=MEM_LIMIT_MIB {
        let mut chunk: Vec<u8> = Vec::new();
        if chunk.try_reserve_exact(1 << 20).is_err() {
            say(format!("grow failed at {} MiB\n", mib - 1)).await;
            return Err(());
        }
        chunk.resize(1 << 20, 1);
        held.push(chunk);
        if mib % 16 == 0 {
            say(format!("grown {mib} MiB\n")).await;
        }
    }
    black_box(&held);
    say(format!("reached {MEM_LIMIT_MIB} MiB\n")).await;
    Ok(())
}

impl bindings::exports::wasi::cli::run::Guest for Component {
    async fn run() -> Result<(), ()> {
        let env = environment::get_environment();
        let len: usize = variable(&env, "GUEST_BYTES")
            .and_then(|value| value.parse().ok())
            .unwrap_or(DEFAULT_BYTES);
        let mode = variable(&env, "GUEST_MODE").unwrap_or_else(|| "nowait".to_string());
        match mode.as_str() {
            "nowait" => write(false, payload(len), false).await,
            "detach" => write(false, payload(len), true).await,
            "both" => {
                write(true, payload(len), true).await;
                write(false, payload(len), true).await;
            }
            "mem" => return grow().await,
            "spin" => {
                say("spinning\n".to_string()).await;
                let mut count = 0u64;
                loop {
                    count = black_box(count.wrapping_add(1));
                }
            }
            "spin8" => {
                say("spinning 8s\n".to_string()).await;
                let start = monotonic_clock::now();
                let mut count = 0u64;
                while monotonic_clock::now() - start < SPIN_NANOS {
                    for _ in 0..100_000 {
                        count = black_box(count.wrapping_add(1));
                    }
                }
            }
            "egress" => match egress().await {
                Ok(status) => say(format!("egress ok {status}\n")).await,
                Err(error) => {
                    write(true, format!("egress err {error}\n").into_bytes(), false).await;
                    return Err(());
                }
            },
            _ => {}
        }
        Ok(())
    }
}
