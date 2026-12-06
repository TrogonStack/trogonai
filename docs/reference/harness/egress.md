# Isolated command egress policy

`TROGONAI_AGENT_EGRESS_POLICY` names a host JSON file used by the Docker execution
composition. `trogonai-harness-egress` owns the listener, certificate authority, outbound TLS,
policy, and secret values. The guest receives a public trust certificate and
uses placeholders in requests.

The listener binds an ephemeral IPv4 loopback port. Each host relay connection
must present a random 32-byte preface before HTTP bytes are admitted. The
preface token and CA private key remain on the host; they are never included in
guest files or environment variables. TLS certificates are generated with
[rcgen](https://docs.rs/rcgen/0.14.10/rcgen/struct.CertificateParams.html) and
served by [Rustls](https://docs.rs/rustls/0.23.45/rustls/server/struct.ServerConfig.html).

```json
{
  "mode": "enforce",
  "rules": [
    {"origin": "https://api.example.com", "methods": ["POST"], "path_prefix": "/v1/jobs"}
  ],
  "secrets": [
    {
      "placeholder": "{{TROGONAI_SECRET_API_TOKEN}}",
      "env": "SERVICE_API_TOKEN",
      "origin": "https://api.example.com",
      "methods": ["POST"],
      "path_prefix": "/v1/jobs"
    }
  ]
}
```

The environment reference is resolved on the host. Missing or empty values
reject the policy. Never put a real credential in a guest command, image,
workspace, or policy JSON. A guest may send an authorization header containing
`Bearer {{TROGONAI_SECRET_API_TOKEN}}`; substitution happens after scope validation.

| Setting | Behavior |
| --- | --- |
| `mode: enforce` | Reject requests outside the allowlist; this is the default |
| `mode: warn` | Permit public HTTPS outside the allowlist and count policy warnings |
| `origin` | Exact HTTPS host and port; no wildcard, credentials, path, or query |
| `methods` | Nonempty list of uppercase supported HTTP methods |
| `path_prefix` | Exact path or descendants at a slash boundary |
| `secrets` | Independently scoped bindings for placeholders in headers and bodies |

`/v1/jobs` matches `/v1/jobs` and `/v1/jobs/123`, not `/v1/jobsecrets`.
Ambiguous traversal and encoded path separators are rejected. Unknown fields,
duplicate placeholders, unsupported methods, and malformed requests fail
closed. URL placeholders are rejected. Warning mode never widens a secret's
scope and never permits a prohibited resolved address. The CLI reports the
warning count when the proxy owner closes.

The policy file is limited to 128 KiB, with at most 256 rules and 64 secret
bindings. Secret names use `{{TROGONAI_SECRET_NAME}}` with uppercase letters, digits,
and underscores. Secret values are bounded to 16 KiB, reject line breaks and
NUL bytes, and are zeroed when their configuration is dropped. A prefix ending
in `/` matches descendants beginning with that exact prefix.

Every resolved address must pass `trogonai-harness-tools::url_policy::is_public_address`.
This rejects cloud metadata, loopback, private, and other nonpublic targets.
The checked addresses are supplied directly to the upstream connector through a
custom [ureq resolver](https://docs.rs/ureq/3.4.2/ureq/unversioned/resolver/trait.Resolver.html),
without a separate unchecked DNS lookup. Redirects are
returned without being followed, so a later destination needs its own policy
check. Inherited proxy settings are ignored by the host transport.

The proxy handles HTTP/1.1 and HTTPS CONNECT interception with validated HTTPS
upstream connections. It
does not tunnel arbitrary protocols or upgrade to WebSockets. Request bodies
are buffered up to 1 MiB and responses up to 16 MiB. A proxy admits at most 16
connections with 15-second socket read/write timeouts and a 15-second upstream
request deadline. Request headers are bounded to 32 KiB and 128 fields. The Docker relay
uses frames up to 16 KiB and at most 16 simultaneous connections. These bounds
make this transport unsuitable for unbounded streams and large downloads.

Duplicate headers, chunked request transfer, Expect/Continue, and HTTP/2 are
rejected. Request bodies require Content-Length. Upstream content encoding must
be identity. Responses are buffered for redaction before being returned, and
each response closes its connection. Dropping the proxy closes admitted sockets
and joins the listener and connection workers.

The proxy strips hop-by-hop headers and uses its own request framing. Literal
secret values echoed in upstream headers or bodies are replaced with their
placeholders before returning to the guest. This is not a guarantee against
a trusted endpoint deliberately encoding or transforming a credential; only
grant credentials to destinations you trust with them.

## Upstream trust

Upstream TLS is verified on the host against the public roots bundled into the
binary, plus any extra roots named by `TROGONAI_AGENT_EXTRA_CA_FILE` or
`SSL_CERT_FILE` (see [Trust an extra certificate authority](/how-to/harness/trust-an-extra-ca)).
Extra roots are only added; they never replace the bundled roots, and
certificate and hostname verification stay on. A file that cannot be used stops
startup before the proxy is built, so the proxy never runs with fewer roots
than were asked for. Upstream requests remain HTTPS-only, resolve only to
public addresses, follow no redirects, and ignore proxy variables.

The extra roots stay on the host. Inside the container, `SSL_CERT_FILE` and the
other trust variables point at the proxy's own per-run CA certificate.

Without an egress policy the container has no network path. Disabling proxy
variables inside it cannot enable direct networking. The Docker daemon socket
is never mounted, and the relay connects only to the host-owned loopback proxy.
See [Docker execution](/how-to/harness/docker-execution) for setup and cleanup.
