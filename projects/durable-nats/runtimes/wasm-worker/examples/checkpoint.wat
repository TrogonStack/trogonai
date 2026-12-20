(component
  (import "durable:nats/workflow@1.0.0" (instance $workflow
    (export "restore-checkpoint" (func (result (option s64))))
    (export "checkpoint" (func (param "state" s64)))
    (export "call" (func (param "name" string) (param "arg" s64) (result s64)))))
  (core module $heap
    (memory (export "memory") 1)
    (data (i32.const 32) "advance"))
  (core instance $mem (instantiate $heap))
  (core func $restore (canon lower (func $workflow "restore-checkpoint")
    (memory (core memory $mem "memory"))))
  (core func $save (canon lower (func $workflow "checkpoint")))
  (core func $call (canon lower (func $workflow "call")
    (memory (core memory $mem "memory"))))
  (core module $guest
    (import "heap" "memory" (memory 1))
    (import "w" "restore" (func $restore (param i32)))
    (import "w" "save" (func $save (param i64)))
    (import "w" "call" (func $call (param i32 i32 i64) (result i64)))
    (func (export "run") (param i64) (result i64)
      (local $value i64)
      (call $restore (i32.const 0))
      (if (i32.load8_u (i32.const 0))
        (then (local.set $value (i64.load (i32.const 8)))))
      (loop $entries
        (local.set $value (call $call (i32.const 32) (i32.const 7) (local.get $value)))
        (if (i64.lt_u (local.get $value) (i64.const 200))
          (then
            (if (i64.ne (local.get 0) (i64.const 0))
              (then
                (if (i64.eqz (i64.rem_u (local.get $value) (local.get 0)))
                  (then (call $save (local.get $value))))))
            (br $entries))))
      (local.get $value)))
  (core instance $guest (instantiate $guest
    (with "heap" (instance $mem))
    (with "w" (instance
      (export "restore" (func $restore))
      (export "save" (func $save))
      (export "call" (func $call))))))
  (func (export "run") (param "input" s64) (result s64)
    (canon lift (core func $guest "run"))))
