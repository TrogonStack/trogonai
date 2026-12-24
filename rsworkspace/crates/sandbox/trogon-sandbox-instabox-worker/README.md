 # Sandbox InstaBox worker

 `trogon-sandbox-instabox-worker` is a sandbox worker for the InstaBox hosted
 machine platform. It leases one InstaBox machine per sandbox, answers lease
 operations over NATS, and keeps what it created recoverable across restarts.
 The `trogon-sandbox-instabox-worker` binary runs it.

 ## Types

 - `InstaboxConfig` holds the worker's settings, built from `InstaboxConfigParts`
   and checked for consistency. `InstaboxTemplate`, `InstaboxApiKey` and
   `InstaboxEndpoint` are the parsed pieces. An endpoint must use HTTPS unless its
   host is loopback.
 - `InstaboxApi` is the machines REST client. It never follows redirects, so the
   API key cannot leave the configured endpoint. `MachineId`, `MachineState`,
   `Operation`, `PublicPort` and `ExecResult` are the shapes it returns.
 - `InstaboxProvider` implements `trogon_sandbox_protocol::Provider`. It validates
   each lease, creates and deletes machines, runs commands, writes and reads
   files, publishes ports, and suspends and resumes machines. Machines carry an
   owner marker in their metadata, so the worker only ever deletes what it
   created.
 - `InstaboxWorker` serves a provider on NATS: targeted lease dispatch through the
   durable attempt ledger, cleanup requests, lease operations, heartbeats and the
   authority check.

 ## Behavior

 - A lease must be ephemeral, not prewarmed, unprivileged, and name the worker's
   template as its image. Workspace sources, remote mounts, drives, user-defined
   network policies, filesystem policies, secret bindings, platform options, users
   and disk sizes are refused.
 - Exposed ports are published at public URLs that carry no authentication. The
   URL is the capability, and the API key is never returned.
 - Commands run through the native exec endpoint with an argv, working directory,
   environment and deadline.
 - Files move through the native file endpoints, so binary content is exact.
 - Suspend and resume are offered as pause and resume.
 - Native snapshots are not implemented.
 - On start and on shutdown the worker deletes every machine it owns.

 ## Fit

 The wire types come from `trogon-sandbox-contract`. Dispatch verification, the
 attempt ledger, the authority guard, heartbeats and large-payload transfer come
 from `trogon-sandbox-protocol`.

 ## Running

 The binary reads its settings from flags or `TROGON_SANDBOX_INSTABOX_*`
 environment variables, and the API key from `INSTABOX_API_KEY`. It stops on
 interrupt after in-flight requests finish.
