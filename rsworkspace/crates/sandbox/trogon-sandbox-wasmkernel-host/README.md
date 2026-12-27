# wasmkernel sandbox host

`trogon-sandbox-wasmkernel-host` runs one [wasmkernel](https://github.com/Aditya1404Sal/wasmkernel) sandbox for one
lease: an Alpine Linux guest whose kernel and programs run as WebAssembly inside this process, without KVM, root or a
container. The worker starts one host per lease and talks to it over stdin and stdout in the
[wasmkernel host protocol](../trogon-sandbox-wasmkernel-protocol/README.md). wasmkernel brings its own wasmtime
version, which is why it lives in a binary of its own.

## Start a host

The operator supplies the kernel set. The host never downloads one.

```sh
trogon-sandbox-wasmkernel-host \
  --kernels "$KERNELS" --kernels-sha256 "sha256:$SHA256SUMS_DIGEST" \
  --cache-dir "$CACHE" --state-dir "$LEASE_DIRECTORY" --cpus 2 --memory-mib 512
```

`--kernels` is a folder with `smp.wasm`, `alpine.erofs` and `SHA256SUMS`. `--kernels-sha256` is the digest of
`SHA256SUMS`, which pins the other two files; all three are checked before the guest starts.

| Option | Default | Sets |
| --- | --- | --- |
| `--cache-dir` | required | Compiled kernel and prepared base, shared by the hosts of one account |
| `--state-dir` | required | Saved states of this lease. The host holds an exclusive `flock` on the folder until it ends |
| `--restore`, `--restore-sha256` | | Saved state to start from, and its digest |
| `--cpus` | 2 | 1 to 16 |
| `--memory-mib` | 512 | 256 to 4096. The guest's files live in this memory too |
| `--prepare` | empty | Shell script run once as root in the base |
| `--prepare-allow-hosts` | none | Host names `--prepare` may reach, separated by commas: exact, or `*.` for subdomains |
| `--prepare-time-limit-seconds` | 600 | Time limit of `--prepare` |
| `--max-time-limit-seconds` | 86400 | Longest time limit a command may ask for |
| `--max-output-bytes` | 67108864 | Bytes of each of stdout and stderr a command passes on |
| `--max-file-bytes` | 16777216 | Largest file and largest stdin |
| `--max-running-per-sandbox` | 16 | Commands, file operations and saves at once |
| `--max-tasks` | 512 | Live guest tasks. At least 128, and 16 more for each CPU |

Both folders are made when missing. They must belong to this account and be writable by no other, because the cache
holds code this process loads and saved states hold a guest's memory. Anyone who can write to the cache folder can run
code in every host that uses it.

`--doctor` takes the same options without a state folder. It starts a sandbox, runs a command, takes a snapshot, prints
one line of JSON and exits with a nonzero status when anything fails.

## Lifetime

The host ends when stdin ends, during startup and while commands run alike, and the guest ends with it. It also ends,
with an `error` first, when the guest shuts down. On start it replaces itself once to drop the inherited environment.
Logs go to stderr. They hold the output of `--prepare`, and never a lease's commands, variables or file contents.

## Commands and files

- A command is an argument list. Each argument is quoted on its own and `exec` replaces the shell, so the exit status
  and signal are the program's. A program that is not found ends with status 127, and a `cwd` that does not exist with
  status 1.
- The quoted command, its variables and its `cwd` may take 64512 bytes together, since the guest receives them in one
  frame. Send more as stdin or as a file.
- Each command starts in a fresh shell state. A run ends with its program, also when a program it left in the
  background still has the run's output open. That program stays until the sandbox ends, or until it writes to the output
  nobody reads any more, which is a `SIGPIPE`. Give a background program output of its own. A time limit or a `kill` ends the command's process group.
- Commands run as `user` or `root`, the two accounts wasmkernel offers. There is no terminal, and stdin is given whole
  when the command starts.
- Output past the limit is dropped from the end, and each stream says so for itself. A worker that keeps the head and
  the tail does that with what it receives.
- A file is read or written whole. A write follows the guest's umask, keeps the mode of an existing file, is not atomic
  and needs the directory to exist. wasmkernel has no call for mode, stat, list, mkdir or remove, so those run as
  commands.

## Network

The guest has no network: no connection and no name lookup leaves it. A program in the guest that connects to port 80 or
443 can see the connect succeed, because wasmkernel's own network stack accepts there to read the name that is asked for
and refuses after that. Nothing is sent on and nothing comes back. wasmkernel's `Egress::Policy` can hold a guest to
one public host and port, but it refuses loopback, private and this machine's own addresses before the policy is asked,
so it cannot reach an egress proxy that runs beside the sandbox. `tests/host/egress_policy_tests.rs` shows both. A list
of allowed names is not offered for a sandbox either, since wasmkernel checks only the first request of a connection
against it.

`--prepare-allow-hosts dl-cdn.alpinelinux.org` lets `--prepare` install packages. The host builds the base in a machine
of its own that has this network and runs the operator's script alone. That machine is gone before the lease's sandbox
starts, and the sandbox is made without a network whether the base was just built, came from the cache or was replaced
by a saved state. A start from the cache takes about 0.1 s longer with this option. The names are not part of what tells
one base from another: after a change to them alone, clear the cache folder or change the script.

## Save and restore

`save` writes the running guest, memory, files and processes, to one compressed file in the state folder. The guest
runs on. It is refused while a command runs. A host with another state folder can start from that file, as often as
wanted and while the source runs. It needs the same kernel set, `--cpus` and `--memory-mib`; anything else is refused.
wasmkernel itself checks the first two. It would restore a guest with the memory it was saved with, so the host
compares that one.

Every sandbox restored from one file starts with the same memory, including keys and tokens its programs held. The
kernel's random numbers differ. Restore only files from a trusted place: the digest proves which file it is, not who
made it.

Hosts with the same kernel set, CPUs, memory, `--max-tasks` and `--prepare` share one prepared base in the cache folder.
Hosts that start together on an empty cache each build it, and the last one to finish leaves its own.

## Test with a real guest

```sh
WASMKERNEL_TEST_SET="$KERNELS" cargo test -p trogon-sandbox-wasmkernel-host --test host -- --ignored
```

The tests in `egress_policy_tests` and `public_network_tests` need the public network as well, and fail without one. Add
`real_guest_tests` to leave them out.
