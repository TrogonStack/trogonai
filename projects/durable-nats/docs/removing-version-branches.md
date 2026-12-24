# How to remove a `ctx.version` branch

Use this when a change guarded by `ctx.version(change_id, latest)` has been deployed long enough that you want to delete the `0` branch, and later the call itself. The semantics of the call are in [Versioning](replay-semantics.md#versioning).

## Check the change

```sh
durable-nats versions check <change_id> [--fn <name>] [--since <rfc3339|epoch-ms>] [--json] \
  --nats-url nats://localhost:4222 --origin my-app
```

| Flag | Meaning |
|---|---|
| `--fn` | Only consider runs whose `workflow:fn` equals the name. Use it when the change lives in one function. |
| `--since` | Take this instant as the cutoff instead of deriving it. |
| `--json` | Print the report as JSON: `change_id`, `cutoff`, `zero_branch_removable`, `call_removable`, `blockers`, `pending_runs_with_marker`. |

Exit code `0` means the `0` branch can be removed, `2` means it cannot, `1` means the check itself failed (connection, bad arguments).

## What the check decides

A run is a promise that carries a non-empty `workflow:target`. The check looks at every pending run (restricted by `--fn` when given) and at every version marker for the change (tag `workflow:version` equal to `change_id`, with ID `<run>/version/<change_id>` or `<run>.version.<change_id>`).

The cutoff is `--since` when given. Otherwise it is the creation time of the earliest marker for the change whose decided version is 1 or more, which is the first run that saw the new code. With `--fn`, only markers of runs of that function count. When there is no such marker, there is no cutoff.

A pending run blocks the removal of the `0` branch when:

- it has a marker for the change and the marker decided `0` (a resolved marker holds the version in its value, a pending marker in its param);
- it has a marker whose version cannot be read, for example a rejected marker or malformed data;
- it has no marker and was created before the cutoff, because it may still reach the call after the run has already passed that sequence position and be decided `0`;
- it has no marker and there is no cutoff, because no run is known to have taken the new code.

The server cannot tell whether an unmarked run is already past the call, so the last two rules are conservative: they can block when the run would in fact have taken the new code, never the reverse. The check assumes every worker runs the new code from the cutoff on.

The `ctx.version` call itself can be deleted only when the `0` branch is removable and no pending run has a marker for the change, whatever its value.

## Remove the code

1. Deploy the code that guards the change with `ctx.version` and wait until it is the only code running.
2. Run `versions check`. If it exits `2`, read the blockers: wait for those runs to finish, or settle them, then run it again. A blocker whose reason is an unmarked run created before the cutoff clears when that run settles or reaches the call and gets a marker.
3. When it exits `0`, delete the `0` branch and keep `ctx.version`, so runs that already hold a marker still resolve to `latest`.
4. Run the check again later. When `call_removable` is `true` in the report, delete the `ctx.version` call. Markers already stored are harmless and do not need cleanup, since markers never consume a sequence number.
