# Sandbox policy command line

`trogon-sandbox-policy-cli` is the command line front end of
`trogon-sandbox-policy-exec`. It runs one command under the filesystem and
network policy of a settings file, and exits with the command's status.

## Binaries

- `trogon-sandbox-policy [options] [command...]` runs `command` in the sandbox.
  `-c <command>` runs a command string through the shell instead.
  `-s, --settings <path>` names the settings file, `~/.sandbox-settings.json`
  when unset. `-d, --debug`, or a non-empty `TROGON_SANDBOX_POLICY_DEBUG`,
  logs what the sandbox decides on standard error.
  `--guest-view` shows the command a guest filesystem.
  `--allow-unknown-settings-keys` drops unknown settings keys with a warning
  instead of refusing them.
- `trogon-sandbox-policy proxy [args...]` and `trogon-sandbox-policy-proxy`
  run only the HTTP proxy, deciding every request through a decider on
  inherited file descriptors. `--help` lists the listener, decider, lifeline
  and CA options.
- On Windows, `trogon-sandbox-policy windows-install` provisions the
  `trogon-sandbox` user account and the WFP filters, then makes the user
  profile readable to sandboxed commands except for credential stores.
  `windows-uninstall` removes them. Both take `--help`.

## Effective grants

With `--debug`, the command's direct access is printed before the command
starts, one `Grant:` line each. This is access no policy decision is made
about while it runs, so it shows up nowhere else:

- every writable root, including the runtime's default write paths, with the
  `denyWrite` entries inside it;
- reads, which are open apart from the `denyRead` entries;
- the guest workspace mount, under `--guest-view`;
- `allowedDomains` entries and opaque tunnels, which pass through uninspected,
  and addresses allowed by address;
- protections that are weaker than the default, such as every Unix socket or
  local port binding.

The broker logs the same kind of list for each lease it creates; see the
broker's README.

```
[SandboxDebug] Grant: write: /work except /work/.git
[SandboxDebug] Grant: read: every path except /Users/me/.ssh
[SandboxDebug] Grant: network: api.example.com passes through uninspected
```

## Unknown settings keys

A settings file that holds a key the schema does not define is refused, and
the error names the key. `--allow-unknown-settings-keys` drops such keys
instead and prints a warning for each, with `--debug`. It applies to the
settings file and to control descriptor updates alike.

## Entries that decide nothing

In `filesystem.allowWrite` and `filesystem.denyWrite`, an entry that another
entry of the same list already covers is refused. That means the same path, a
path inside a listed directory, or a name a listed pattern matches. The error
names both entries, for example `"/work/build" decides nothing:
filesystem.allowWrite.0 ("/work") already covers every path it names`. Entries
are compared as written, with `~` and relative paths made absolute but no
symlink followed, so a list that names both `/tmp/x` and `/private/tmp/x` is
judged the same on every host. The read lists are not checked: a `denyRead`
entry inside another can still decide, when an `allowRead` entry re-opens the
outer one.

The domain lists are checked the same way. An `allowedDomains` entry is
refused when another one already allows every destination it names, as
`*.example.com` does for `api.example.com`, or when a `deniedDomains` entry
refuses all of them. A `deniedDomains` entry is refused when another one
already refuses everything it names. Neither list is ordered, so of two
identical entries the later one is refused. An entry only partly covered is
kept, so `*.example.com` allowed with `admin.example.com` denied still carves
out `admin`. Domain entries are named by their spelling, for example
`"api.example.com" decides nothing: "*.example.com" already allows every
destination it names`. The broker refuses a lease's network policy the same
way. There `rules` are tried in order, so a rule is refused only when an
earlier rule, or a denied domain, covers it. Deny ranges are checked before
anything else, so the broker also refuses an `allow_ranges` entry that lies
inside a `deny_ranges` entry, and a rule for a single address one holds.
An IPv4-mapped range such as `::ffff:10.0.0.0/104` counts as the IPv4 range it
spells; other ranges are compared within their own address family.
Request rules are tried in order too, so the broker refuses a request rule an
earlier one matches every request of: the earlier rule names every domain and
method the later one does, its path prefix is the later one's or lies above it
on a segment boundary, and each header it asks for the later one asks for too.

## Settings updates on a control descriptor

`--control-fd <fd>` reads settings updates while the command runs. The
descriptor must be 3 or higher and should be a dedicated read-only end: the
command inherits `/dev/null` in its place, and only this process reads the
channel.

- Each line is one complete settings document in the same JSON format as the
  settings file. Blank lines are ignored.
- A line that does not parse, that holds a key the settings schema does not
  define (the report names it), or that the sandbox cannot enforce, is reported
  on standard error and ignored; the previous settings stay in force.
  `--allow-unknown-settings-keys` accepts such a line, dropping the unknown key
  with a warning.
- When the channel ends, the command keeps running under the last settings.
- When the channel fails before it delivers any update, the command is
  stopped and the exit status is a failure, since it asked for a channel it
  did not get. A failure after an update only closes the channel.

## Fit with the other sandbox crates

The sandbox itself is `trogon-sandbox-policy-exec`. On Windows the binary also
dispatches to `trogon-sandbox-fence-helper` for the network fence, set up with
`trogon-sandbox-windows-fence`.
