# Verify terminal handoff

## Run an isolated stack on macOS

Install the workspace tools, JavaScript dependencies and `nats-server`. From the repository root, run these commands on a trusted development machine. The local stack uses throwaway credentials and binds to loopback.

```sh
(cd rsworkspace && mise exec -- cargo build -p trogon-sandbox-dev -p trogon-sandbox-broker -p trogon-sandbox-ws-gateway -p trogon-sandbox-subprocess-worker -p trogon-sandbox-egress-proxy)
(cd tsworkspace/packages/sandbox-ws-client && mise exec -- pnpm build)
mise exec -- node tsworkspace/packages/sandbox-ws-client/acceptance/terminal-handoff-local.mjs
```

The runner starts a broker, NATS, a subprocess worker and two gateways. It kills the gateway that opened the shell, waits for the ownership claim to expire and checks the PID and a shell variable through the surviving gateway. It runs the handoff check through a loopback proxy with two independent test sessions and checks the broker's lease inventory before and after expiry. The lease uses a sleeping placeholder process. This verifies a real PTY with local authentication fixtures. Physical devices, Board sign-in and live agent probes need separate verification.

## Check a deployed Board edge

Use a dedicated, disposable sandbox with a real POSIX shell at an empty prompt. Open it with persistence enabled and detach its writer before starting. Leave enough time for the check to attach before the gateway's detached-terminal timeout. Disable automatic lease renewal for this run. Keep the gateway sessions and Board sessions valid through the sandbox deadline and the following 15 seconds. Synchronize the runner and broker clocks.

From the repository root, use the workspace Node version and installed package dependencies. Inject these variables into the check process through your credential manager. Keep cookies out of files, command arguments, shell history and debug logs.

| Variable                                  | Value                                                                                                                                                                                    |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `HANDOFF_ORIGIN`                          | Canonical HTTPS Board origin without a trailing slash. HTTP is allowed only on loopback.                                                                                                 |
| `HANDOFF_COOKIE_A`, `HANDOFF_COOKIE_B`    | Cookie request headers without the field name, from separate sign-ins by the same identity. Include any routing cookies. Both sessions need the same sandbox tenant and service account. |
| `HANDOFF_LEASE_ID`, `HANDOFF_TERMINAL_ID` | Existing sandbox lease and persistent terminal identifiers.                                                                                                                              |
| `HANDOFF_EXPIRES_AT_MS`                   | Authoritative sandbox lease expiry in Unix milliseconds, within 30 minutes. Board task and browser session deadlines are separate.                                                       |

Run the live check with the variables already injected.

```sh
node tsworkspace/packages/sandbox-ws-client/acceptance/terminal-handoff.mjs
```

The check expects distinct session tags at `/auth/session` and HTTP 401 or 403 for an anonymous upgrade to `/v1/ws`. It uses the same origin for every request and refuses redirects. It sends shell commands that set, print and unset `handoff_nonce`. It also sends a harmless `:` to verify input denial. It never opens or closes a terminal, provisions a lease or changes routing. A failed run may leave the variable in the shell. Connections close on completion.

A pass requires exclusive input, live read-only output, replay on a fresh writer connection and the same shell nonce and PID throughout. It also requires a viewer exit between the supplied deadline and 15 seconds later, unchanged authenticated sessions and a refused attachment on a previously successful socket. A disconnect or generic error fails the check. Investigate the named stage on failure. For routing failures, check gateway affinity across both sessions and reconnects. Check which gateway instance owns the active terminal.

The check simulates devices with separate cookies and sockets. It does not exercise browser UI, identify a particular gateway replica or independently establish why the terminal ended. Correlate the deadline with broker expiry records and the upgrades with edge routing logs for those claims.

Run the local tests without deployment access or credentials.

```sh
node --test tsworkspace/packages/sandbox-ws-client/acceptance/terminal-handoff.test.mjs
```

The fixture runs a local `/bin/sh` over pipes with a simulated HTTP and WebSocket edge. It does not exercise a sandbox PTY or the deployed authentication service.
