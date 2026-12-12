#![allow(dead_code)]

pub fn wat_str(text: &str) -> String {
    text.bytes().map(|b| format!("\\{b:02x}")).collect()
}

pub fn module(function: &str, args: &str, body: &str) -> String {
    format!(
        r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "rpc" (func $rpc (param i32 i32 i32 i32) (result i32)))
  (import "durable" "detached" (func $detached (param i32 i32 i32 i32) (result i32)))
  (import "durable" "await_child" (func $await_child (param i32 i32) (result i32)))
  (import "durable" "external" (func $external (param i32 i32) (result i32)))
  (import "durable" "outcome_len" (func $len (result i32)))
  (import "durable" "outcome_read" (func $read (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "{function}")
  (data (i32.const 128) "{args}")
  (func $finish (param $status i32) (result i64)
    (if (result i64) (i32.eqz (local.get $status))
      (then (i64.extend_i32_u (call $len)))
      (else (i64.sub (i64.const 0) (i64.extend_i32_u (call $len))))))
  (func (export "run") (param $input i64) (result i64)
    (local $n i32)
    {body}))
"#,
        function = wat_str(function),
        args = wat_str(args),
    )
}

pub fn call_text(name: &str, function: &str, args: &str) -> String {
    format!(
        "(call ${name} (i32.const 0) (i32.const {}) (i32.const 128) (i32.const {}))",
        function.len(),
        args.len()
    )
}

pub fn rpc_guest(function: &str, args: &str, with_now: bool) -> String {
    let now = if with_now { "(drop (call $now))" } else { "" };
    module(
        function,
        args,
        &format!("{now} (call $finish {})", call_text("rpc", function, args)),
    )
}

pub fn detached_guest(function: &str, args: &str) -> String {
    module(
        function,
        args,
        &format!(
            "(drop {}) (i64.extend_i32_u (call $len))",
            call_text("detached", function, args)
        ),
    )
}

pub fn detach_then_await_guest(function: &str, args: &str) -> String {
    module(
        function,
        args,
        &format!(
            "(drop {}) (local.set $n (call $read (i32.const 512) (i32.const 64)))
             (call $finish (call $await_child (i32.const 512) (local.get $n)))",
            call_text("detached", function, args)
        ),
    )
}

pub fn await_missing_guest(handle: &str) -> String {
    module(
        handle,
        "",
        &format!(
            "(call $finish (call $await_child (i32.const 0) (i32.const {})))",
            handle.len()
        ),
    )
}

pub fn external_guest(id: &str, with_now: bool) -> String {
    let now = if with_now { "(drop (call $now))" } else { "" };
    module(
        id,
        "",
        &format!(
            "{now} (call $finish (call $external (i32.const 0) (i32.const {})))",
            id.len()
        ),
    )
}
