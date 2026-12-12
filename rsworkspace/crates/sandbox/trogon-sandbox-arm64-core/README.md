# ARM64 machine core

This Rust crate compiles to a freestanding WebAssembly module. It interprets little-endian A64 instructions and loads thin ARM64 Mach-O executables or images carrying the arm64 boot header. Each module instance owns its registers, guest RAM, and UART queues. The browser machine and Wasmtime library can cold boot, checkpoint, and fork a machine through their existing core ABI.

## Run the firmware acceptance check

Build the module from the Rust workspace. On Apple Silicon, assemble the included firmware with the Xcode command-line tools. Set `SANDBOX_ARM64_FIRMWARE` to the output file you want to create.

```sh
cargo build --release --target wasm32-unknown-unknown -p trogon-sandbox-arm64-core
export SANDBOX_ARM64_CORE="$PWD/target/wasm32-unknown-unknown/release/trogon_sandbox_arm64_core.wasm"
xcrun clang --target=arm64-apple-macos11 -nostdlib -lSystem -Wl,-e,_start \
  -o "$SANDBOX_ARM64_FIRMWARE" crates/sandbox/trogon-sandbox-arm64-core/tests/firmware/console.S
cargo test -p trogon-sandbox-wasm-machine --test machine \
  independent_arm64_firmware_runs_and_forks_on_wasmtime -- --ignored --exact
```

From the repository root, set `SANDBOX_CHROME` to the Chromium executable or `SANDBOX_FIREFOX` to the Firefox executable. Setting both selects Firefox. Each firmware test launches its own browser profile. Chromium runs headless. Firefox opens a window by default so WebGPU tests can use the hardware adapter.

```sh
node --test tsworkspace/packages/sandbox-wasm-host/tests/arm64-chromium.test.js
```

For CPU and network checks with headless Firefox, set `SANDBOX_FIREFOX_HEADLESS=1` and select the corresponding tests. Keep the matching firmware paths exported. On macOS, the tested headless Firefox configuration had no WebGPU adapter. Run the full suite in a window to check GPU behavior.

```sh
SANDBOX_FIREFOX_HEADLESS=1 node --test --test-name-pattern='UART forks|DHCP|HTTP request' \
  tsworkspace/packages/sandbox-wasm-host/tests/arm64-chromium.test.js
```

The program exercises the stack, integer and SIMD registers, and an EL1 synchronous exception and return. It sets the floating-point rounding mode and cumulative saturation flag in EL0 and checks both after restoring a checkpoint. It reads a byte from the base disk, writes to a PL011 UART, and waits for input. Both hosts checkpoint the waiting program, write different lowercase characters to each fork, and verify uppercase replies. The browser reads a raw disk chunk and Wasmtime reads a DEFLATE-compressed chunk.

To exercise the block device with the same commands, assemble `tests/firmware/virtio-block.S` in place of `tests/firmware/console.S`. This firmware enumerates a modern PCI block function, sets up a split descriptor queue, reads a base sector, then writes and flushes a private copy. It waits for each completion with WFI. The guest handler acknowledges INTID 36, reads the device interrupt status and signals end-of-interrupt. The driver checks the used ring and verifies that the interrupt cleared. Each UART character checks that the current sector still matches guest CPU state before changing it. In an interactive serial session, `?` reads the current sector's first byte and `=` reads the immutable base.

## Guest block storage

The device tree describes a PCI ECAM host at `0x4010000000`. A guest can enumerate block function `00:01.0`, assign its 16 KiB BAR in the 32-bit MMIO window beginning at `0x10000000`, and discover the common, notification, ISR and device-specific registers through the PCI capability list. INTx pin A maps to GIC SPI 4. Reading the ISR clears the device's pending level.

The device supports a split queue of up to 128 entries, 512-byte logical sectors and synchronous reads, writes and flushes. Guest writes allocate private sectors as needed, with a 128 MiB overlay limit per machine. A full overlay reports an I/O error for a write that needs new sectors. The packed base remains immutable. Checked checkpoints carry the PCI configuration, queue positions, interrupt status and private sectors so that each restored machine can continue independently.

## Guest Ethernet

PCI function `00:02.0` exposes a modern VirtIO network card with MAC `02:dc:72:00:00:01`, MTU 1500 and INTx A routed to GIC SPI 5. Queue 0 receives Ethernet frames and queue 1 transmits them. The host supplies link status and exchanges whole Ethernet frames without an FCS. A host can retry delivery when the guest has no receive buffers. Completing a transmit descriptor transfers the frame to the host.

To test the card directly, assemble `tests/firmware/virtio-net.S` with the firmware command above, set `SANDBOX_ARM64_NET_FIRMWARE` to that executable and run the following from the Rust workspace. The guest sends a local Ethernet test frame, handles INTID 37 and receives distinct replies after a checkpoint.

```sh
cargo test -p trogon-sandbox-arm64-core --test network -- --ignored
```

### Run an HTTP request from firmware

The first-party virtual gateway offers DHCP on a private Ethernet segment. It assigns the guest `10.0.2.15`, the gateway `10.0.2.2` and the DNS server `10.0.2.3`. DNS maps guest queries to synthetic IPv4 addresses. The gateway recovers the original hostname when opening a TCP stream. The browser checks the hostname and port against its relay grants. The managed host accepts the configured guest control and bootstrap destinations. Checkpoints preserve assigned DNS names and require the network to finish outstanding transfers.

From the Rust workspace, set `SANDBOX_ARM64_NETWORK_FIRMWARE` to an output path, and build the HTTP fixture with the Xcode command-line tools. Use the compiled first-party module in `SANDBOX_ARM64_CORE`.

```sh
xcrun clang --target=arm64-apple-macos11 -Os -ffreestanding -fno-stack-protector \
  -fno-vectorize -fno-slp-vectorize -nostdlib -lSystem -Wl,-e,_network_start \
  -o "$SANDBOX_ARM64_NETWORK_FIRMWARE" \
  crates/sandbox/trogon-sandbox-arm64-core/tests/firmware/network-http.c \
  crates/sandbox/trogon-sandbox-arm64-core/tests/firmware/network-start.S
export SANDBOX_ARM64_NETWORK_FIRMWARE SANDBOX_ARM64_CORE
cargo test -p trogon-sandbox-wasm-machine --test machine \
  arm64_guest_uses_virtio_ethernet_for_a_wisp_http_exchange -- --ignored --exact
```

For the DHCP and DNS scenario, compile the same source a second time with `-DNETWORK_DISCOVERY` and export `SANDBOX_ARM64_DISCOVERY_FIRMWARE` pointing to that output. The browser test uses a loopback WebSocket relay to verify the resolved hostname and exact destination grant.

Both builds enter through `network-start.S`, which maps the guest RAM as Normal memory and the UART, PCI ECAM and device BARs as Device memory before entering the C guest. The packet code uses unaligned integer accesses that require Normal memory; MMU-disabled data accesses use Device attributes.

The firmware makes a TCP connection to `10.0.2.2:8080`, requests `/fixture`, and prints the bytes it verified. From the repository root, with a browser executable selected as described above, run the same guest against a granted package mirror and an empty grant.

```sh
node --test --test-name-pattern='HTTP request' tsworkspace/packages/sandbox-wasm-host/tests/arm64-chromium.test.js
```

## Guest compute

With an enabled WebGPU adapter, the browser exposes PCI function `00:03.0`. The guest discovers a 64-bit shared-memory BAR through the PCI capability list, assigns it in the high MMIO window, and sends compute requests through the split virtqueue. Completion sets INTx pin A, routed to GIC SPI 6. Guest clients can allocate buffers, create queues, and submit buffer copies, fills and supported compute kernels.

Bit 1 of the PCI device configuration and device-info reply advertises acceptance of precompiled Apple AIR libraries. The browser enables it when the running core exposes library enumeration and shader translation. A buffer-only host leaves it clear. The kernels in `tests/firmware/compute.metal` exercise 32-bit integer buffer arithmetic and floating-point matrix loops. The tiled matrix kernel uses fixed-size threadgroup arrays, group and local thread coordinates, and uniform threadgroup barriers. Source compilation, function constants, dynamic threadgroup memory and unimplemented AIR instructions return the unsupported-operation status. Malformed libraries return an invalid-input error. Individual kernel translation occurs when the host creates a WebGPU pipeline variant for the requested workgroup size.

The host refuses a checkpoint while a guest client owns compute resources or has work outstanding. Closing the client releases its allocations and clears their contents. A device reset also clears the shared aperture. Once idle, a checked checkpoint includes the assigned BAR, queue state and remaining shared-memory pages. Each restored guest owns an independent copy.

Assemble `tests/firmware/virtio-gpu.S` with the same Mach-O command as the console firmware and export its path as `SANDBOX_ARM64_GPU_FIRMWARE`. The browser check exercises PCI discovery, a guest-visible fill, busy-save refusal and independent idle forks. To run the native queue and duplicate-completion checks, use the same firmware:

```sh
cargo test -p trogon-sandbox-arm64-core --test gpu -- --ignored
```

For a guest-originated kernel dispatch, compile `tests/firmware/compute.metal` with the Xcode Metal compiler and linker. From the Rust workspace, with `SANDBOX_ARM64_METAL_LIBRARY` pointing to the resulting library and `SANDBOX_ARM64_GPU_COMPUTE_FIRMWARE` naming the firmware output, run:

```sh
xcrun clang --target=arm64-apple-macos11 -nostdlib -lSystem -Wl,-e,_start \
  "-DGPU_TEST_LIBRARY=\"$SANDBOX_ARM64_METAL_LIBRARY\"" \
  -o "$SANDBOX_ARM64_GPU_COMPUTE_FIRMWARE" crates/sandbox/trogon-sandbox-arm64-core/tests/firmware/virtio-gpu.S
```

The firmware checks the compiled-library capability, uploads the library, chooses `add_bias`, binds two buffers, dispatches four groups of four threads and checks every output word. To include `multiply_matrices`, assemble the same firmware with `-DGPU_TEST_MATRIX=1` and export the output as `SANDBOX_ARM64_GPU_MATRIX_FIRMWARE`. The additional test dispatches a 64 by 64 matrix multiplication, then compares all 4,096 floats in guest memory against the expected row permutation.

### Verify compiled Metal shaders on WebGPU

From the repository root on a Mac with the Metal toolchain installed, compile the test library and point the browser test at the resulting file. Set `SANDBOX_ARM64_CORE` to the built Wasm module and select Chromium or windowed Firefox as described above.

```sh
export SANDBOX_ARM64_METAL_LIBRARY="$PWD/compute.metallib"
xcrun -sdk macosx metal -c rsworkspace/crates/sandbox/trogon-sandbox-arm64-core/tests/firmware/compute.metal -o compute.air
xcrun metallib compute.air -o "$SANDBOX_ARM64_METAL_LIBRARY"
node --test --test-name-pattern='compiled Metal' tsworkspace/packages/sandbox-wasm-host/tests/arm64-chromium.test.js
```

The test loads the library directory, translates the selected AIR entry point to WGSL for each workgroup size and reads the results from a non-fallback WebGPU adapter. It checks integer arithmetic with different binding slots and compares a 64-by-64 floating-point matrix multiplication against the CPU result. The matrix exercises loops, conditional branches and values carried between loop iterations. Source compilation, unsupported instructions, function constants and dynamic threadgroup memory can return an unsupported-operation result.

### Verify tiled threadgroup matrix multiplication

After compiling the current `compute.metal`, point `SANDBOX_ARM64_TILED_METAL_LIBRARY` at that library for the direct WebGPU check. The `multiply_matrices_tiled` kernel uses two static 16-by-16 float tiles per workgroup. Sixteen workgroups multiply two 64-by-64 matrices. Each group synchronizes after filling the tiles and again before overwriting them for the next part of the product. The direct check compares all 4,096 values with a CPU calculation.

To exercise the guest PCI command path, set `SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE` to a new output path. Assemble the guest from the repository root and run both checks with a hardware WebGPU browser.

```sh
export SANDBOX_ARM64_TILED_METAL_LIBRARY="$SANDBOX_ARM64_METAL_LIBRARY"
export SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE
xcrun clang --target=arm64-apple-macos11 -nostdlib -lSystem -Wl,-e,_start \
  "-DGPU_TEST_LIBRARY=\"$SANDBOX_ARM64_TILED_METAL_LIBRARY\"" -DGPU_TEST_TILED_MATRIX=1 \
  -o "$SANDBOX_ARM64_GPU_TILED_MATRIX_FIRMWARE" rsworkspace/crates/sandbox/trogon-sandbox-arm64-core/tests/firmware/virtio-gpu.S
node --test --test-name-pattern='tiled Metal matrix|guest-submitted tiled matrix' \
  tsworkspace/packages/sandbox-wasm-host/tests/arm64-chromium.test.js
```

The guest writes a row-permutation matrix and distinct input values, submits the tiled dispatch over PCI, and checks every returned float in guest memory. The original `SANDBOX_ARM64_METAL_LIBRARY` and `SANDBOX_ARM64_GPU_MATRIX_FIRMWARE` checks also accept the earlier three-kernel library.

## Machine profile

The machine starts with one CPU. It decodes instructions at the guest program counter and reports the PC and encoding on an unsupported instruction. The interpreter supports integer arithmetic, branches, integer and SIMD transfers, selected vector operations and EL1 system registers. Stage-one translation supports 4 KiB and 16 KiB pages. Instruction and data aborts save the fault address and exception state before entering the EL1 vector.

The CPU has banked EL1 stacks, a local exclusive monitor and single-core atomic memory operations. Its self-hosted debug registers support instruction breakpoints, data watchpoints and single stepping. Physical and virtual timers compare their deadlines with a deterministic counter. The counter advances with retired instructions and can advance to a device deadline while the CPU waits in WFI. GICv3 routes timer interrupts 30 and 27 to the guest. Firmware configures the distributor, redistributor and CPU interface, acknowledges its timer in the IRQ vector and returns to the interrupted code.

The PL011 console starts at `0x09000000`. Its guest driver reads receive data and FIFO flags, configures the UART, and masks or acknowledges interrupts on SPI 1. A read-only storage window at `0x1000000000` reads through the host's sparse disk callback. Snapshots include guest RAM, UART queues and registers, the interrupt controller, timers, integer and SIMD registers, and translation and exception state. The enclosing host checkpoint binds that state to the core and disk digests.

The arm64 image loader places the initrd and a flattened device tree in RAM and passes the tree address in X0. The Darwin bootloader transfers control to its announced kernel entry. The kernel enables address translation and executes at upper virtual addresses. Reaching user space and executing a command still requires further CPU and device implementation. The worker's network-control preflight requires a guest network device and authenticated control channel.

## Implementation references

The CPU decoder and device model are written in this crate. The Mach-O acceptance firmware is assembled from the source in `tests/firmware/console.S`. The build uses Rust and its standard library, the workspace's `flate2` package, and the existing browser or Wasmtime machine interface.

- Arm publishes the A-profile instruction architecture and the PL011 register definitions. [Architecture Reference Manual](https://developer.arm.com/documentation/ddi0487/latest) · [PL011 UART](https://developer.arm.com/documentation/ddi0183/latest)
- Apple describes Mach-O segments, sections, and load commands. [Mach-O overview](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/CodeFootprint/Articles/MachOOverview.html)
- The arm64 image entry contract specifies image placement, initial registers and device tree alignment. [Booting AArch64 Linux](https://docs.kernel.org/arch/arm64/booting.html)
- The Devicetree specification defines the binary header, reservations, structure and strings blocks. [Flattened Devicetree format](https://devicetree-specification.readthedocs.io/en/stable/flattened-format.html)
- OASIS specifies the modern PCI capabilities, split virtqueues and block request layout. [Virtual I/O Device (VIRTIO) Version 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)
