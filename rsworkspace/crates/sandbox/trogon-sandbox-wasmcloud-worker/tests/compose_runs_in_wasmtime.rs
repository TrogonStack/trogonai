#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Composes a tiny fixture guest with the real runner and stdio components, then serves one
//! `wasi:http` request through the result in wasmtime, in process, over the p3 HTTP bindings.
//!
//! This needs `target/components/trogon-sandbox-wasmcloud-{runner,stdio}.wasm`, which
//! `mise run sandbox:wasmcloud-runner` builds. It fails loudly when they are missing. Bazel does not
//! build them, so the BUILD file marks this test manual.

use std::num::NonZeroU32;
use std::path::PathBuf;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty};
use trogon_sandbox_wasmcloud_worker::{Composer, GuestAdmission, MemoryCap, RunExit, RunOutcome, RunnerArtifacts};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::error::Context as _;
use wasmtime::{Config, Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_http::p3::Request;
use wasmtime_wasi_http::p3::bindings::Service;
use wasmtime_wasi_http::{WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView};

const TOKEN: &str = "p3a-test-token";

struct NoHooks;
impl WasiHttpHooks for NoHooks {}

struct Ctx {
    table: ResourceTable,
    wasi: WasiCtx,
    http: WasiHttpCtx,
    hooks: NoHooks,
}

impl WasiView for Ctx {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for Ctx {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.hooks,
        }
    }
}

fn components_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/sandbox-wasmcloud")
}

fn fixture() -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello-guest.wasm"))
        .expect("the fixture guest is checked in")
}

/// A guest whose `run` returns `ok` only when its environment lacks `TROGON_RUN_TOKEN` and still has
/// `GUEST_VAR`, so the run's exit says what the guest saw. It imports only `get-environment`.
const ENV_PROBE_GUEST: &str = r#"
(component
  (import "wasi:cli/environment@0.3.0" (instance $env
    (export "get-environment" (func (result (list (tuple string string)))))
  ))
  ;; The shape wit-component emits: one module owns the memory, and the lowered import reaches it
  ;; through a shim table that a fixup module fills, so only one core instance touches a memory.
  (core module $shim
    (type $get_t (func (param i32)))
    (table (export "$imports") 1 1 funcref)
    (func (export "get-environment") (param i32)
      (call_indirect (type $get_t) (local.get 0) (i32.const 0)))
  )
  (core instance $shim_i (instantiate $shim))
  (core module $main
    (import "env" "get-environment" (func $get (param i32)))
    (memory (export "memory") 1)
    (global $bump (mut i32) (i32.const 4096))
    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      (local.set $p (i32.and
        (i32.add (global.get $bump) (i32.sub (local.get 2) (i32.const 1)))
        (i32.sub (i32.const 0) (local.get 2))))
      (global.set $bump (i32.add (local.get $p) (local.get 3)))
      (local.get $p))
    (data (i32.const 16) "TROGON_RUN_TOKEN")
    (data (i32.const 48) "GUEST_VAR")
    (func $eq (param $p i32) (param $n i32) (param $q i32) (param $m i32) (result i32)
      (local $i i32)
      (if (i32.ne (local.get $n) (local.get $m)) (then (return (i32.const 0))))
      (block $done
        (loop $next
          (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
          (if (i32.ne (i32.load8_u (i32.add (local.get $p) (local.get $i)))
                      (i32.load8_u (i32.add (local.get $q) (local.get $i))))
            (then (return (i32.const 0))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $next)))
      (i32.const 1))
    (func (export "run") (result i32)
      (local $ptr i32) (local $len i32) (local $token i32) (local $var i32)
      (call $get (i32.const 0))
      (local.set $ptr (i32.load (i32.const 0)))
      (local.set $len (i32.load (i32.const 4)))
      (block $done
        (loop $next
          (br_if $done (i32.eqz (local.get $len)))
          (if (call $eq (i32.load (local.get $ptr)) (i32.load offset=4 (local.get $ptr)) (i32.const 16) (i32.const 16))
            (then (local.set $token (i32.const 1))))
          (if (call $eq (i32.load (local.get $ptr)) (i32.load offset=4 (local.get $ptr)) (i32.const 48) (i32.const 9))
            (then (local.set $var (i32.const 1))))
          (local.set $ptr (i32.add (local.get $ptr) (i32.const 16)))
          (local.set $len (i32.sub (local.get $len) (i32.const 1)))
          (br $next)))
      ;; result discriminant: 0 is ok, 1 is err
      (i32.or (local.get $token) (i32.eqz (local.get $var))))
  )
  (core instance $main_i (instantiate $main (with "env" (instance $shim_i))))
  (alias core export $main_i "memory" (core memory $memory))
  (alias core export $main_i "realloc" (core func $realloc))
  (core func $get (canon lower (func $env "get-environment") (memory $memory) (realloc $realloc)))
  (core module $fixup
    (import "" "$imports" (table 1 1 funcref))
    (import "" "0" (func $get (param i32)))
    (elem (i32.const 0) func $get)
  )
  (core instance (instantiate $fixup
    (with "" (instance (export "$imports" (table $shim_i "$imports")) (export "0" (func $get))))))
  (type $run_t (func async (result (result))))
  (func $run (type $run_t) (canon lift (core func $main_i "run")))
  (instance $run_i (export "run" (func $run)))
  (export "wasi:cli/run@0.3.0" (instance $run_i))
)
"#;

/// A guest whose `run` calls `wasi:cli/exit` with `ok` (`STATUS` 0) or `err` (`STATUS` 1) instead of
/// returning, the way a command-line guest ends early.
fn exit_guest(status: u8) -> Vec<u8> {
    wat::parse_str(format!(
        r#"
(component
  (import "wasi:cli/exit@0.3.0" (instance $exit
    (export "exit" (func (param "status" (result))))
  ))
  (core func $exit (canon lower (func $exit "exit")))
  (core module $main
    (import "wasi" "exit" (func $exit (param i32)))
    (func (export "run") (result i32)
      (call $exit (i32.const {status}))
      unreachable)
  )
  (core instance $main_i (instantiate $main
    (with "wasi" (instance (export "exit" (func $exit))))))
  (type $run_t (func async (result (result))))
  (func $run (type $run_t) (canon lift (core func $main_i "run")))
  (instance $run_i (export "run" (func $run)))
  (export "wasi:cli/run@0.3.0" (instance $run_i))
)
"#
    ))
    .expect("the exit guest is valid")
}

async fn composed(budget_mib: u32) -> Vec<u8> {
    composed_guest(fixture(), budget_mib).await
}

async fn composed_guest(guest: Vec<u8>, budget_mib: u32) -> Vec<u8> {
    let artifacts = RunnerArtifacts::load(&components_dir())
        .await
        .expect("build the components first: mise run sandbox:wasmcloud-runner");
    let admitted = GuestAdmission::admit(guest).expect("the guest is admissible");
    let capped = MemoryCap::from_mib(NonZeroU32::new(budget_mib).expect("nonzero"))
        .apply(&admitted)
        .expect("the guest caps");
    Composer::new(artifacts)
        .compose(&capped)
        .expect("composes")
        .into_bytes()
}

/// Serves one `POST /run` through the composed component and returns the status and body.
async fn serve(component: &[u8], env: &[(&str, &str)], token: &str) -> wasmtime::Result<(u16, Vec<u8>)> {
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    let engine = Engine::new(&config)?;
    let component = Component::new(&engine, component)?;

    let mut wasi = WasiCtxBuilder::new();
    wasi.env("TROGON_RUN_TOKEN", TOKEN);
    for (name, value) in env {
        wasi.env(name, value);
    }
    let mut store = Store::new(
        &engine,
        Ctx {
            table: ResourceTable::default(),
            wasi: wasi.build(),
            http: WasiHttpCtx::new(),
            hooks: NoHooks,
        },
    );
    let mut linker = Linker::new(&engine);
    wasmtime_wasi::p2::add_to_linker_async(&mut linker).context("linking wasi:cli@0.2.x")?;
    wasmtime_wasi::p3::add_to_linker(&mut linker).context("linking wasi:cli@0.3.x")?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker).context("linking wasi:http@0.3.x")?;
    let service = Service::instantiate_async(&mut store, &component, &linker).await?;

    let request = http::Request::builder()
        .method("POST")
        .uri("http://lease.localhost/run")
        .header("x-trogon-run-token", token)
        .body(Empty::<Bytes>::new())?;
    let (request, io) = Request::from_http(&mut store.data_mut().hooks, request);
    store
        .run_concurrent(async |store| {
            let (served, ()) = futures::try_join!(
                async {
                    let response = match service.handle(store, request).await? {
                        Ok(response) => response,
                        Err(code) => wasmtime::bail!("the handler failed: {code:?}"),
                    };
                    let response = store.with(|store| response.into_http(store, async { Ok(()) }))?;
                    let (parts, body) = response.into_parts();
                    let body = body.collect().await.context("collecting the body")?.to_bytes();
                    wasmtime::error::Ok((parts.status.as_u16(), body.to_vec()))
                },
                async { io.await.context("consuming the request body") }
            )?;
            Ok(served)
        })
        .await?
}

#[tokio::test(flavor = "multi_thread")]
async fn the_composed_component_runs_the_guest_and_captures_its_output() {
    let component = composed(64).await;
    let (status, body) = serve(&component, &[("GUEST_VAR", "from-host")], TOKEN)
        .await
        .expect("served");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let outcome = RunOutcome::from_json(&body).expect("the runner's shape");
    assert_eq!(outcome.exit, RunExit::Ok);
    assert_eq!(
        String::from_utf8_lossy(&outcome.stdout),
        "hello from guest\nGUEST_VAR=from-host\n"
    );
    assert_eq!(String::from_utf8_lossy(&outcome.stderr), "warn line\n");
    assert!(!outcome.stdout_truncated && !outcome.stderr_truncated);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_guest_reports_an_err_exit() {
    let component = composed(64).await;
    let (status, body) = serve(&component, &[("GUEST_FAIL", "1")], TOKEN).await.expect("served");
    assert_eq!(status, 200);
    assert_eq!(RunOutcome::from_json(&body).expect("shape").exit, RunExit::Err);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_token_is_a_403_and_the_guest_never_runs() {
    let component = composed(64).await;
    let (status, body) = serve(&component, &[], "not-the-token").await.expect("served");
    assert_eq!(status, 403);
    assert!(!String::from_utf8_lossy(&body).contains("hello from guest"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trapping_guest_is_a_500() {
    let component = composed(64).await;
    let result = serve(&component, &[("GUEST_TRAP", "1")], TOKEN).await;
    match result {
        Ok((status, _)) => assert_eq!(status, 500),
        // wasmtime may surface the trap to the embedder before the runner answers.
        Err(error) => assert!(format!("{error:?}").to_lowercase().contains("unreachable"), "{error:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_guest_environment_lacks_the_run_token_while_the_runner_still_authenticates() {
    let guest = wat::parse_str(ENV_PROBE_GUEST).expect("the probe guest is valid");
    let component = composed_guest(guest, 64).await;
    let (status, body) = serve(&component, &[("GUEST_VAR", "from-host")], TOKEN)
        .await
        .expect("served");
    assert_eq!(
        status,
        200,
        "the runner read the token: {}",
        String::from_utf8_lossy(&body)
    );
    let outcome = RunOutcome::from_json(&body).expect("the runner's shape");
    assert_eq!(
        outcome.exit,
        RunExit::Ok,
        "the guest saw TROGON_RUN_TOKEN, or lost GUEST_VAR"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_env_probe_guest_reports_a_missing_guest_var() {
    // Guards the probe itself: without GUEST_VAR it must answer err, so an ok above means something.
    let guest = wat::parse_str(ENV_PROBE_GUEST).expect("the probe guest is valid");
    let component = composed_guest(guest, 64).await;
    let (status, body) = serve(&component, &[], TOKEN).await.expect("served");
    assert_eq!(status, 200);
    assert_eq!(RunOutcome::from_json(&body).expect("shape").exit, RunExit::Err);
}

/// Pins what `wasi:cli/exit` does under the composition: wasmtime turns the call into an exit error
/// that aborts the whole instance, even for `ok`, so the runner never answers and the guest's output
/// is lost. On a host that is a failed invocation (an HTTP 500 or a dropped connection), which the
/// worker reports as a guest trap or exit.
async fn served_exit(status: u8) -> wasmtime::Result<(u16, Vec<u8>)> {
    let component = composed_guest(exit_guest(status), 64).await;
    serve(&component, &[], TOKEN).await
}

fn assert_exit_aborts_the_instance(result: wasmtime::Result<(u16, Vec<u8>)>, code: i32) {
    let error = match result {
        Ok((status, body)) => panic!("the runner answered {status}: {}", String::from_utf8_lossy(&body)),
        Err(error) => error,
    };
    let exit = error.downcast_ref::<wasmtime_wasi::I32Exit>();
    assert_eq!(exit.map(|exit| exit.0), Some(code), "{error:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_that_exits_ok_aborts_the_instance_instead_of_answering() {
    assert_exit_aborts_the_instance(served_exit(0).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_that_exits_err_aborts_the_instance_instead_of_answering() {
    assert_exit_aborts_the_instance(served_exit(1).await, 1);
}
