# Browser Wasm machine host

`BrowserMachine.open(assets, boot, options)` starts an ARM64 machine in a dedicated Web Worker. The application supplies a compatible core Wasm module and immutable guest assets. The disk is sparse: `chunks` maps each present zero-based chunk index to its packed bytes. Absent chunks read as zeroes. The caller can obtain blobs from its own storage, cache or file picker. The Worker preloads present chunks and serves synchronous device reads from memory. Budget for the packed disk and guest RAM on each machine.

Binary archive publication remains deferred. Use locally built tools and operator-supplied assets. First-party Darwin cold startup, authenticated worker binding and full SDK/CLI acceptance remain unverified. Console-firmware checkpoint tests and operator fixture results establish their specific inputs.

## Open a local console

From this package directory, run `python3 -m http.server 8000 --bind 127.0.0.1` and open `http://127.0.0.1:8000/console/`. Serve the package over HTTPS when hosting on another machine. Choose a local image directory with `disk.json` and its `chunks/`. The archive packaging configuration includes a default emulator; its publication remains deferred. An image can select a compatible emulator by including its own `runtime.wasm`. When serving directly from the source tree, supply `runtime.wasm` in the image. Cold boot also reads `kernel` and `initrd.cpio.gz`. To start from the image's initial state, select **Image boot snapshot** and include `snapshot.kwsn`.

Select **Start machine** and enter a command in **Guest input**. **Save checkpoint** downloads the running guest state. To resume it, select the same image directory, choose **Saved checkpoint**, and open the downloaded file. Opening a checkpoint in another tab creates an independent machine. The console sends guest input over the local worker's serial channel. Guests start offline by default. Select a directory under **Local package mirror** before starting or restoring a machine to serve its files read-only at `http://10.0.2.2:8080/`. Forks start offline. Stop the machine when finished. The browser discards guest changes made since the last saved checkpoint.

## Embed a machine

```js
import { BrowserMachine } from '@trogonai/sandbox-wasm-host';

const decoder = new TextDecoder();
const machine = await BrowserMachine.open(
  assets,
  {
    kind: 'cold',
    kernel,
    initrd,
    initrdGzip: true,
    arguments: bootArguments,
    memoryMiB: 512,
  },
  {
    signal,
    onConsole(bytes) {
      terminal.write(decoder.decode(bytes, { stream: true }));
    },
  },
);
machine.write('uname -s -m\r');
const saved = await machine.checkpoint();
machine.close();
const resumed = await BrowserMachine.open(assets, { kind: 'checkpoint', state: saved });
resumed.close();
```

Opening completes when the emulator has booted or restored its machine state. Guest readiness comes from the guest itself. Console bytes use a single UART stream. Checkpoints contain guest memory and disk changes and should be stored as private workspace data. Restoration checks the exact module and packed base disk digests. `fork(options)` opens an independent Worker at a checkpoint. Pass `{ kind: 'bootSnapshot', state }` only for a raw initial state trusted by the operator. A machine belongs to its tab. Closing it or aborting its signal terminates the Worker, including a nonresponsive machine. Await `closed` to distinguish an explicit close, a guest halt and a runtime failure.

## Fork an interactive Darwin guest

Build the [clone-aware guest kernel](../../../rsworkspace/crates/sandbox/trogon-sandbox-wasm-machine/README.md#clone-a-darwin-ram-checkpoint) and use a matching ARM64 core. Set `entropy: 'darwin-xnu'` and include `-trgclone` in the cold boot arguments. The local console already selects these options. After guest startup, call `await machine.fork(options)` or open the same checkpoint in several workers.

Each worker supplies fresh Web Crypto randomness and the current UTC time. The worker waits for XNU to acknowledge the update before making the clone available. A previous `TRGARM25` Darwin snapshot requires a new cold boot. Capture before starting authenticated applications because the checkpoint copies existing application secrets and user-space random generators.

## Offline assets

To import a raw image from your own build, run `trogon-sandbox-pack-disk` and retain the resulting `disk.json` and `chunks/` together. Map `totalBytes` to `assets.disk.size`, `chunkSize` to `assets.disk.chunkBytes`, and each index in `presentChunks` to its `chunks/{idx}.bin` asset. Use the manifest's `compression` value. [Raw disk import](../../../rsworkspace/crates/sandbox/trogon-sandbox-wasm-machine/README.md#packed-disk-format)

Use a `Blob` to supply bytes directly, or pass `{ url, sha256, byteLength }` for a module, disk chunk, kernel, initrd or trusted boot snapshot. The worker retrieves a pinned asset over HTTPS, verifies its size and SHA-256 digest, and writes it to the origin-private file system. Loopback HTTP is supported for development. A later launch verifies the cached bytes before use, including when the asset URL is unavailable. Downloads omit credentials and reject redirects. The browser controls storage quota and eviction.

## Guest network

Grant a package mirror or relay explicitly in the session options.

```js
const network = {
  mirror: new Map([['/packages/tool.pkg', pinnedPackage]]),
  relay: {
    url: 'wss://relay.example.org',
    destinations: [{ host: 'packages.example.org', port: 443 }],
  },
};
const machine = await BrowserMachine.open(assets, boot, { network, signal });
```

The guest can fetch named mirror entries with HTTP GET or HEAD at `http://10.0.2.2:8080`. Each entry supplies a blob or a pinned asset. The WebSocket relay uses Wisp v1 TCP frames. The worker checks each requested host and port before forwarding the connection. Configure the relay operator's egress policy for those destinations. Each machine starts with its own grants. Close live network streams before checkpointing.

## Metal compute

Pass `{ metal: { sharedMemoryMiB: 64 } }` to configure a guest compute device on a secure origin with a WebGPU adapter. The supplied core must implement the Metal device ABI and translation of compiled Metal libraries to WGSL. The guest needs the matching VirtIO driver. Direct compute dispatches, storage buffers, inline arguments and buffer blits are supported. The tested tiled matrix kernel uses static threadgroup arrays and uniform barriers across 16 workgroups. The host rejects unsupported commands, partially filled threadgroups and overlapping writable bindings. Release the guest's GPU resources before checkpointing.

In an operator-supplied fixture measurement, Headless Chrome on an Apple Metal 3 adapter ran a guest 64 × 64 matrix multiplication with maximum error zero. Warm restoration of that fixture's shell-ready snapshot reached a Darwin command receipt in 4.5 seconds while populating an empty asset cache and 2.8 seconds with the asset URLs unavailable and the cache populated. Both measurements used a 512 MiB guest. These are fixture-specific warm restore timings; first-party Darwin cold boot and managed SDK/CLI readiness remain unverified. Hardware, browser storage and guest images affect these timings.

## Portable checkpoints

The browser and Wasmtime hosts share the `TRGVM001` envelope. After its eight-byte magic, it contains the SHA-256 of the Wasm module, the SHA-256 of the packed base disk manifest, the SHA-256 of the emulator state, then the state bytes. The manifest identity includes disk size, chunk size, compression, and the ordered index and digest of each present chunk. Restore with the same module and packed base. The hashes check identity and integrity. Store snapshots in a tenant-controlled location because they contain guest memory.

To exercise both host directions with the ARM64 console firmware, build the Rust integration test with `cargo test -p trogon-sandbox-wasm-machine --test portable_checkpoint --no-run` in the Rust workspace. Set `SANDBOX_WASMTIME_CHECKPOINT_TEST` to the emitted test executable. Set `SANDBOX_ARM64_CORE`, `SANDBOX_ARM64_FIRMWARE` and `SANDBOX_CHROME` as described in the ARM64 core guide, then run `node --test tests/arm64-chromium.test.js` from this package. [ARM64 core guide](../../../rsworkspace/crates/sandbox/trogon-sandbox-arm64-core/README.md)

## Running the fixture checks

Run `node --test tests/*.test.js` from this package. Set `SANDBOX_WASM_FIXTURES` to an operator fixture directory containing `runtime.wasm`, `kernel`, `initrd.cpio.gz`, `snapshot.kwsn`, `disk.json` and `chunks/`. The guest fixture needs `uname`, `cksum`, `curl` and a shell-ready boot snapshot. Set `SANDBOX_CHROME` to a Chromium executable to exercise OPFS, mirror access and the guest matrix computation. The compute fixture additionally needs a compatible guest driver and `/usr/local/bin/metal-demo` reporting a verified 64 × 64 matrix product.

To check whether a Darwin guest file survives transfer between hosts, build the managed runner with `cargo test -p trogon-sandbox-wasm-machine --bin trogon-sandbox-wasm-machine --no-run` in the Rust workspace. Set `SANDBOX_DARWIN_CHECKPOINT_TEST` to the absolute path of the emitted test executable. With the fixture and browser configured above, run `node --test tests/chromium.test.js` from this package. Chromium writes the file and sends a checkpoint over loopback. Wasmtime verifies its checksum, updates the file and returns a checkpoint. Chromium checks the update and verifies that the original guest still has its original bytes.

### Verify a first-party cold boot

This is an opt-in acceptance procedure whose real-OS result remains unverified. A console-firmware checkpoint exchange or an operator-supplied warm snapshot does not complete this gate.

Use an operator-authorized Darwin fixture with `kernel`, `initrd.cpio.gz`, `disk.json` and its `chunks/` directory. Set `SANDBOX_WASM_FIXTURES` to its absolute path. Set `SANDBOX_ARM64_CORE` to the exact Wasm file built from the first-party core, and `SANDBOX_CHROME` or `SANDBOX_FIREFOX` to a browser executable.

From the Rust workspace, run the Wasmtime cold boot and obtain the checkpoint-exchange executable.

```sh
export SANDBOX_FIRST_PARTY_COLD=1
cargo test --locked -p trogon-sandbox-wasm-machine --bin trogon-sandbox-wasm-machine \
  fixture_tests::first_party_wasmtime_cold_shell_persists_a_file -- --ignored --exact --nocapture
export SANDBOX_DARWIN_CHECKPOINT_TEST="$(
  cargo test --locked -p trogon-sandbox-wasm-machine --bin trogon-sandbox-wasm-machine \
    --no-run --message-format=json |
    jq -r 'select(.reason == "compiler-artifact" and .profile.test and .target.name == "trogon-sandbox-wasm-machine") | .executable'
)"
```

From this package, run `node --test tests/chromium.test.js`. The browser boots the selected module from the kernel and disk, runs `uname -s -m`, writes a file and checks its checksum. Wasmtime resumes the browser checkpoint and updates the file. The browser checks both the returned update and the original guest's unchanged contents. The separate Wasmtime cold test also verifies a file after restoring its own checkpoint. Both tests report the selected module's SHA-256.

With the same environment, set `TROGON_SANDBOX_TEST_DARWIN_MANIFEST` to a managed worker manifest configured for a guest with the sandbox actor. Run `cargo test --locked -p trogon-sandbox-darwin-worker --test signed_worker` from the Rust workspace. This mode checks the worker's module pin against the selected Wasm bytes before starting its test broker and enables the signed provider suite. [Wasmtime Darwin worker setup](../../../docs/how-to/sandbox/run-a-wasm-darwin-worker.md)

A halted browser machine resolves `machine.closed` with its reason, `programCounter` and retired `instructions`. Both counters are BigInts. When the first-party interpreter encounters an unsupported instruction, `instruction` contains the unsigned 32-bit opcode. The standalone browser console and Wasmtime terminal display this location after the final serial output.
