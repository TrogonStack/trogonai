# Wasm fixture tests

The [ignored-test inventory](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/ignored-tests.tsv) records tests that require explicit fixtures or hardware. A normal `cargo test` run skips them. Compiling a test or recording it in the inventory does not demonstrate that its fixture ran.

Run the Rust commands below from `rsworkspace`, using the repository toolchain. Select one exact test and supply its required inputs. Keep the module, fixture and expected-result identities with the result. A synthetic firmware, device or restored-state result covers that scenario; cold Darwin readiness and public SDK/CLI acceptance require their own successful workflows.

## Native core integration tests

Use the target and test name from the table:

```sh
cargo test --locked -p trogon-sandbox-arm64-core --test TARGET TEST -- --ignored --exact
```

The corpus collectors write synthetic interpreter input and expected-state files. Set their output variable to a new directory path that does not yet exist. Hardware-oracle tests require independently obtained ARM64 hardware records in the format checked by the named test.

| Target | Exact test | Required fixture |
|---|---|---|
| `fp_access` | `collect_scalar_conversion_access_states` | `ARM64_SIMD_SCALAR_ACCESS_CORPUS`, a new output directory |
| `fp_access` | `collect_float_immediate_access_states` | `ARM64_FMOV_ACCESS_CORPUS`, a new output directory |
| `scalar_float_immediate` | `collect_float_immediate_states` | `ARM64_FMOV_CORPUS`, a new output directory |
| `simd_scalar_integer_to_float` | `collect_simd_scalar_integer_to_float_states` | `ARM64_SIMD_SCALAR_CORPUS`, a new output directory |
| `single_structure` | `collect_single_structure_full_states` | `ARM64_SINGLE_STRUCTURE_CORPUS`, a new output directory |
| `scalar_float_immediate` | `immediate_moves_match_native_hardware_records` | `ARM64_FMOV_HW_INPUT` and `ARM64_FMOV_HW_EXPECTED`, matching opcode/input and native result records |
| `simd_scalar_integer_to_float` | `scalar_conversions_match_native_hardware_records` | `ARM64_SIMD_SCALAR_HW_INPUT` and `ARM64_SIMD_SCALAR_HW_EXPECTED`, matching input and native result records |
| `single_structure` | `public_machine_matches_native_hardware_structure_records` | `ARM64_SINGLE_STRUCTURE_ENCODINGS`, a JSON array of rows with hexadecimal `opcode` strings, and `ARM64_SINGLE_STRUCTURE_NATIVE`, native structure result records |
| `integer_to_float_hardware` | `integer_to_float_full_hardware_corpus_matches_architectural_results` | `SANDBOX_INT_TO_FLOAT_FIRMWARE` and `SANDBOX_INT_TO_FLOAT_EXPECTED` |
| `scalar_arithmetic_hardware` | `scalar_arithmetic_full_hardware_corpus_matches_architectural_results` | `SANDBOX_FP_ARITHMETIC_FIRMWARE` and `SANDBOX_FP_ARITHMETIC_EXPECTED` |
| `scalar_compare_hardware` | `scalar_compare_full_hardware_corpus_matches_architectural_results` | `SANDBOX_FP_COMPARE_FIRMWARE` and `SANDBOX_FP_COMPARE_EXPECTED` |
| `scalar_conditional_hardware` | `scalar_conditional_full_hardware_corpus_matches_architectural_results` | `SANDBOX_FP_CONDITIONAL_FIRMWARE` and `SANDBOX_FP_CONDITIONAL_EXPECTED` |
| `scalar_sqrt_hardware` | `scalar_sqrt_full_hardware_corpus_matches_architectural_results` | `SANDBOX_FSQRT_FIRMWARE` and `SANDBOX_FSQRT_EXPECTED` |
| `network` | `ethernet_queue_completions_wake_the_guest_and_fork_independently` | `SANDBOX_ARM64_NET_FIRMWARE`, assembled from `tests/firmware/virtio-net.S` |
| `gpu` | `guest_gpu_completions_reset_and_idle_forks` | `SANDBOX_ARM64_GPU_FIRMWARE`, assembled from buffer-only `tests/firmware/virtio-gpu.S` |

The assembly recipes and browser firmware checks are in the [ARM64 core guide](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-arm64-core/README.md). The batched hardware tests consume an operator-provided executable and the independently captured expected UART records. The synthetic corpus collectors do not produce those independent hardware results.

## Instruction-fetch replay and corpus capture

These native Rust library tests exercise the interpreter's instruction-fetch behavior:

```sh
cargo test --locked -p trogon-sandbox-arm64-core --lib \
  mmu::instruction_fetch_tests::instruction_fetch_memo_collects_synthetic_coherence_states \
  -- --ignored --exact
cargo test --locked -p trogon-sandbox-arm64-core --lib \
  mmu::instruction_fetch_tests::instruction_fetch_memo_synthetic_native_matches_frozen_baseline_state \
  -- --ignored --exact
```

Set `ARM64_FETCH_MEMO_CORPUS` to a new output directory for capture. Without this variable the capture helper writes no corpus, so retain and check the generated `cases.tsv` and its state files. Replay requires `ARM64_FETCH_MEMO_INITIAL_STATE` and `ARM64_FETCH_MEMO_EXPECTED`, the frozen synthetic 16 KiB-page input and expected state for the fixed instruction batch.

## Optional boot-observation fixtures

The core's default build leaves the observation features disabled. Each emitter creates `fixture.json` and `synthetic.snapshot` in the new directory named by `SANDBOX_BOOT_OBSERVATION_SYNTHETIC_OUT`. Select a separate new output directory for each command.

```sh
cargo test --locked -p trogon-sandbox-arm64-core --features boot-observation --lib \
  boot_observation::tests::emit_synthetic_boot_observation_fixture -- --ignored --exact
cargo test --locked -p trogon-sandbox-arm64-core --features boot-observation-v2 --lib \
  boot_observation::tests::emit_synthetic_boot_observation_v2_fixture -- --ignored --exact
```

The matching host tests use exact module, metadata and snapshot hashes embedded in their source. Supply the qualified artifact set matching those hashes; a changed module or regenerated fixture needs its own qualification.

| Exact library test | Required pinned inputs |
|---|---|
| `machine::boot_observation_tests::boot_observation_actual_core_synthetic_state_and_fuel_are_unchanged` | `SANDBOX_BOOT_OBSERVATION_TEST_CORE`, `SANDBOX_BOOT_OBSERVATION_TEST_FIXTURE`, `SANDBOX_BOOT_OBSERVATION_TEST_SNAPSHOT` |
| `machine::boot_observation_tests::boot_observation_v2_actual_core_synthetic_state_and_fuel_are_unchanged` | `SANDBOX_BOOT_OBSERVATION_V2_TEST_CORE`, `SANDBOX_BOOT_OBSERVATION_V2_TEST_FIXTURE`, `SANDBOX_BOOT_OBSERVATION_V2_TEST_SNAPSHOT` |

Run a row with:

```sh
cargo test --locked -p trogon-sandbox-wasm-machine --lib TEST -- --ignored --exact
```

These fixtures check observation categories, full synthetic checkpoint preservation and fuel accounting. Their metadata identifies synthetic input and zero executed guest instructions. They do not establish guest boot progress.

## Hardware compute

Run on a host with a hardware Metal, Vulkan or DX12 adapter:

```sh
cargo test --locked -p trogon-sandbox-compute --lib \
  tests::native_adapter_computes_known_answers_and_preserves_read_only_bindings -- --ignored --exact
cargo test --locked -p trogon-sandbox-compute --lib \
  tests::native_adapter_executes_exact_tiled_firmware_shader -- --ignored --exact
```

The first test creates its own buffers and shader. The tiled test additionally requires `SANDBOX_COMPUTE_TILED_WGSL` pointing to the exact WGSL translated from the tiled firmware's Metal library. Supply that translated shader as an operator fixture; an arbitrary replacement shader would not test the firmware translation path. Both tests refuse unavailable adapters.

## Wasmtime firmware and console tests

Set `SANDBOX_ARM64_CORE` to the exact first-party Wasm module. Assemble the firmware using the [core guide](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/sandbox/trogon-sandbox-arm64-core/README.md), then run a row with:

```sh
cargo test --locked -p trogon-sandbox-wasm-machine --test TARGET TEST -- --ignored --exact
```

| Target | Exact test | Additional fixture |
|---|---|---|
| `machine` | `independent_arm64_firmware_runs_and_forks_on_wasmtime` | `SANDBOX_ARM64_FIRMWARE`, assembled console firmware |
| `machine` | `arm64_guest_uses_virtio_ethernet_for_a_wisp_http_exchange` | `SANDBOX_ARM64_NETWORK_FIRMWARE`, the freestanding HTTP firmware |
| `machine` | `actual_wasm_cold_disk_restore_preserves_writes_and_fork_isolation` | `SANDBOX_ARM64_COLD_DISK_FIRMWARE`, assembled from `virtio-block.S` with `-DCOLD_DISK_RESTORE` |
| `console` | `native_console_cold_boot_and_checked_restore` | `SANDBOX_ARM64_FIRMWARE`, assembled console firmware |
| `console` | `native_console_metal_tiled_dispatch_and_checkpoint` | `SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE` and a native Metal device; use the tiled Metal library and firmware recipe in the core guide |

On native Windows, the parent ConPTY test uses the same core and ready console firmware:

```sh
cargo test --locked -p trogon-sandbox-wasm-machine --test windows_terminal \
  native_windows_console_detaches_restores_and_preserves_console_modes -- --ignored --exact
```

`SANDBOX_CONSOLE_NATIVE` may select the built native console executable; otherwise the test uses its Cargo-built console. The ignored `console_modes_worker` test is an internal worker started by this parent inside its owned pseudoconsole. Invoke the parent test to run it with the required configuration and terminal handles. A non-Windows build does not exercise ConPTY.

## Browser and Wasmtime checkpoint exchange

The browser harness owns the input/output paths and invokes the ignored Rust exchange tests. Build the test executable with `--no-run --message-format=json` and select its matching `compiler-artifact` executable value.

| Ignored test | Build target | Harness and configuration |
|---|---|---|
| `exchange_browser_checkpoint` | `cargo test --locked -p trogon-sandbox-wasm-machine --test portable_checkpoint --no-run --message-format=json` | Set `SANDBOX_WASMTIME_CHECKPOINT_TEST`, `SANDBOX_ARM64_CORE`, `SANDBOX_ARM64_FIRMWARE` and a selected browser executable. Run `node --test tests/arm64-chromium.test.js` from `tsworkspace/packages/sandbox-wasm-host`. |
| `fixture_tests::exchange_darwin_checkpoint` | `cargo test --locked -p trogon-sandbox-wasm-machine --bin trogon-sandbox-wasm-machine --no-run --message-format=json` | Set `SANDBOX_DARWIN_CHECKPOINT_TEST`, `SANDBOX_WASM_FIXTURES` and a selected browser executable. Run `node --test tests/chromium.test.js` from that package. |

Use `SANDBOX_CHROME` or `SANDBOX_FIREFOX` to select the browser. The harness supplies `SANDBOX_CHECKPOINT_IN` and `SANDBOX_CHECKPOINT_OUT` over its loopback exchange. For first-party cold Darwin exchange, set `SANDBOX_FIRST_PARTY_COLD=1` and `SANDBOX_ARM64_CORE` as described in the [browser host guide](https://github.com/TrogonStack/trogonai/blob/main/tsworkspace/packages/sandbox-wasm-host/README.md#verify-a-first-party-cold-boot). An operator-provided warm boot snapshot covers restored execution separately. These commands define an acceptance procedure; they are not a recorded pass for first-party cold Darwin.

## Operator Darwin fixtures and saved-state diagnostics

These tests are manual operator workflows. `SANDBOX_WASM_FIXTURES` selects a fixture directory whose packed disk manifest is `disk.json` with its matching `chunks/`. Cold boot also needs `kernel` and `initrd.cpio.gz`. The restored bootstrap test needs its matching `runtime.wasm` and shell-ready `snapshot.kwsn`.

Run a row with:

```sh
cargo test --locked -p trogon-sandbox-wasm-machine --bin trogon-sandbox-wasm-machine \
  fixture_tests::TEST -- --ignored --exact
```

| Exact test | Required inputs and scope |
|---|---|
| `first_party_wasmtime_cold_shell_persists_a_file` | `SANDBOX_WASM_FIXTURES` with kernel, initrd and packed base disk, plus `SANDBOX_ARM64_CORE`. Requires cold shell readiness, a file write and checksum, then the checksum after restoring its own checkpoint. |
| `restored_guest_uses_one_time_bootstrap_and_reverse_stream` | `SANDBOX_WASM_FIXTURES` with `runtime.wasm`, `snapshot.kwsn` and the matching packed base. The guest must support the one-time bootstrap and reverse-stream control protocol. |
| `first_party_wasmtime_saved_state_execution_diagnostic` | The saved-state inputs below. Executes the fixed diagnostic batches and reports execution locations and dispositions. |
| `first_party_wasmtime_saved_state_single_batch_checkpoint` | The saved-state inputs and an existing private output directory in `SANDBOX_SINGLE_BATCH_CHECKPOINT_DIR`. Retains one fixed restored execution batch. |
| `first_party_wasmtime_restored_state_shell_file_probe` | The saved-state inputs. Checks shell/file behavior after restore and a further checkpoint; it covers restored-state functionality. |

Saved-state inputs are `SANDBOX_ARM64_CORE`, `SANDBOX_WASM_FIXTURES`, `SANDBOX_DIAGNOSTIC_CHECKPOINT` and its exact `SANDBOX_DIAGNOSTIC_CHECKPOINT_SHA256`. Use operator-authorized assets with the matching module and packed base disk. Retain real guest checkpoints and diagnostic outputs as private workspace artifacts. The saved-state probes do not establish cold-boot or public SDK/CLI acceptance.
