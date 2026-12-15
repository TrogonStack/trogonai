# Wasm machine host and serial console

`trogon-sandbox-wasm-machine` runs one ARM64 machine per process using Wasmtime. The worker supplies an emulator core, kernel, initial RAM disk and immutable sparse disk. The process reads these artifacts before boot, verifies the packed disk digest and applies a linear memory limit and instruction fuel budget. Guest writes belong to the current machine.

Binary archive publication remains deferred. Console-firmware checkpoint checks and operator-supplied fixture measurements qualify those inputs. Qualify authenticated startup and SDK/CLI operations against the exact boot assets deployed to the worker.

## Run a guest from your terminal

Use locally built `trogon-sandbox-console` and `trogon-sandbox-pack-disk` with a matching adjacent `trogon-sandbox-arm64-core.wasm`. The dev archive packaging configuration includes these files and the browser app under `browser/console/`; archive publication remains deferred. See the [browser host guide](../../../../tsworkspace/packages/sandbox-wasm-host/README.md) for browser startup from source. Supply your own ARM64 firmware or kernel, initial RAM disk and compatible raw guest disk. The included core runs the project's console firmware. For a Darwin shell, select a core and guest assets that support booting that OS together.

Pack your raw image once. Set `DISK_SHA256` to the digest printed by the packer.

```sh
./trogon-sandbox-pack-disk --input "$RAW_DISK" --output packed
```

Start a serial session using the core beside the executable. Set the RAM size and kernel arguments to the values your image needs. The console runs locally without lease credentials or a network bridge.

```sh
./trogon-sandbox-console --disk packed/disk.json --disk-sha256 "$DISK_SHA256" \
  --save session.checkpoint boot --kernel "$KERNEL" --initrd "$INITRD" \
  --memory-mib "$RAM_MIB" --boot-args "$KERNEL_ARGUMENTS"
```

Press Ctrl-] to detach and save. Resume with the same disk and core. Each restore starts a separate machine from the saved state.

```sh
./trogon-sandbox-console --disk packed/disk.json --disk-sha256 "$DISK_SHA256" \
  restore session.checkpoint
```

For scripted work, pass the machine options before `boot` or `restore`. Use `--wait-for` to hold stdin until the guest prints a known prompt. Use `--expect` to finish when a command produces a distinctive result. For example, with a compatible Darwin kernel and a single-user shell that prints `# `:

```sh
printf 'uname -s -m\r' | ./trogon-sandbox-console \
  --module "$CORE" --disk packed/disk.json --disk-sha256 "$DISK_SHA256" \
  --wait-for '# ' --expect 'Darwin arm64' --timeout-seconds 300 \
  --save shell.checkpoint boot --darwin-ram-clones --kernel "$KERNEL" --initrd "$INITRD" \
  --memory-mib 512 --boot-args 'serial=3 rd=disk0s2 -s'
```

Piped input requires an expected result. A timeout or missing result fails the command. Saving requires a new path. Checkpoints contain guest RAM and disk changes and are saved with private permissions. Restore verifies the core, base disk and checkpoint contents by digest. Use a trusted source for each checkpoint.

## Clone a Darwin RAM checkpoint

Use a trusted single-CPU guest with a seed-scrubbing loader and the matching ARM64 core. In the guest build, after applying the platform patches and before compiling XNU, run this command from the machine host crate.

```sh
python3 guest/darwin/install.py "$GUEST_WORK/kernel/puredarwin"
```

Rebuild the kernel collection and initrd. For the interactive acceptance fixture, also compile [clone_probe.c](guest/darwin/clone_probe.c) against the guest libSystem with the same linker flags as the guest's `cksum`. Install it at `/usr/bin/clone-probe` before packing the test disk. The probe is unnecessary for normal console use.

Start the console with `boot --darwin-ram-clones` as in the scripted example. This supplies host UTC, an independent XNU boot seed and `-trgclone`. Library callers should use `BootEntropy::DarwinXnuRandomSeed` and include `-trgclone` in the boot arguments. Close live network streams and release GPU work before saving. Restore the same checkpoint repeatedly to get independent machines.

Saving advances the guest to a kernel thread call. The parent continues from that point. On each restore the host supplies 32 fresh CSPRNG bytes and UTC microseconds. XNU reseeds its kernel generator and updates the calendar before acknowledging the restore. The host refuses a missing checkpoint boundary or acknowledgement, an early return to user mode and old `TRGARM25` Darwin snapshots. Cold boot the updated image to create a new `TRGARM26` checkpoint. Legacy firmware and Linux snapshots keep their original format.

RAM includes user-space generator state, keys and session credentials. Take checkpoints before starting authenticated applications. Keep managed lease restores on the disk-only cold boot path. Only restore private checkpoints from trusted custody, since a matching digest alone cannot authenticate the guest kernel.

## Worker launch

```sh
trogon-sandbox-wasm-machine \
  --module "$MACHINE_CORE" --kernel "$KERNEL" --initrd "$INITRD" \
  --disk "$DISK_MANIFEST" --disk-sha256 "$PACKED_DISK_DIGEST" \
  --control-disk "$CONTROL_SECTOR" --state-dir "$LEASE_DIRECTORY" \
  --cpus 1 --memory-mib 512 --boot-args "$KERNEL_ARGUMENTS"
```

The supervisor holds stdin open during the lease. EOF retires the host. If the lease directory contains `owner.lock`, the host takes a shared lock before loading artifacts and keeps it until exit. The first stdout line contains `{"state":"running","control_port":PORT}`. The worker connects to that port on loopback and authenticates the guest over mTLS. The guest readiness check follows the process startup report.

The guest uses DHCP or configures `10.0.2.15/24` with gateway `10.0.2.2`. The host delivers the private 64 KiB identity sector once to a guest connection to `192.0.2.1:8111`. Guest connections to `192.0.2.1:8110` carry HTTPS sessions from the worker. The host accepts IP literals for those destinations and rejects all other guest connections. Each guest needs the installed managed Darwin helper and actor reverse-control service. Follow [Wasmtime Darwin worker setup](../../../../docs/how-to/sandbox/run-a-wasm-darwin-worker.md) to install the helper, its launch plist and the actor, then pin the core and packed disk with the image CLI. New leases can start from a private, pinned kernel template captured with `--prepare-ram-template` before the first user instruction. Without a template the host cold boots. Managed provider-native captures always restore disk changes through a fresh boot.

## Host preflight

Pass `--doctor` with the same module, kernel, initrd, packed disk digest, CPU, memory and boot arguments as a launch. Omit the lease directory and control sector. The host verifies the disk, compiles the core with the requested limits, initializes its cold machine state or restores the pinned template, checks the exported control ABI and prints a JSON capability report. A failed check returns a nonzero status. Guest authentication and execution require a subsequent lease launch.

## Packed disk format

On macOS or Linux, import a quiescent raw image into a new directory from the Rust workspace. The input size must be a multiple of 512 bytes.

```sh
cargo run -p trogon-sandbox-wasm-machine --bin trogon-sandbox-pack-disk -- \
  --input "$RAW_DISK" --output "$PACKED_DIRECTORY"
```

The command writes `disk.json` and raw DEFLATE chunks. It omits zero-filled chunks and publishes the directory atomically. An existing destination causes an error. The default chunk size is 262144 bytes. Use `--chunk-bytes` to select a power of two from 4096 through 4194304.

Pass the printed `sha256:…` value to `trogon-sandbox-darwin-image --packed-disk-digest` and pass `$PACKED_DIRECTORY/disk.json` to `--disk`. A direct machine-host invocation takes the hexadecimal portion of that digest in `--disk-sha256`. A browser application can load each `presentChunks` entry as a blob or pin the corresponding file for HTTPS delivery. [Browser host guide](../../../../tsworkspace/packages/sandbox-wasm-host/README.md)

The version-one JSON disk manifest supplies `totalBytes`, `chunkSize`, `compression`, `presentChunks` and the literal path template `chunks/{idx}.bin`. Each present chunk is a regular file next to the manifest under `chunks/`. Missing indices represent zeroes. Supported compression values are `raw`, `lz4` and `deflate`.

The packed disk digest is the SHA-256 of compact UTF-8 JSON with this array shape.

```text
[1,totalBytes,chunkSize,compression,[[index,sha256OfPackedBytes],...]]
```

Sort entries by ascending numeric index and encode SHA-256 digests as 64 lowercase hexadecimal characters. The browser uses the same disk identity for checkpoints.

## Library checkpoints

`Runtime` compiles a core module with operator-selected limits. It supports cold boot, restore of a trusted initial state, and restore of a checked machine checkpoint. `Machine::checkpoint` captures the emulator's guest state, including memory and disk changes. Restoring the same checkpoint in a separate machine creates an independent fork. A checkpoint contains sensitive guest state. Custody and authenticity belong to the caller. The embedded hashes bind the machine core, immutable disk and snapshot contents.
