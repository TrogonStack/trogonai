# Trust an extra certificate authority

Some networks inspect TLS. A corporate proxy or a sandbox re-signs every HTTPS
response with its own certificate authority (CA). The native HTTP transport
trusts the public roots bundled into the binary. Without that CA, every request
to a model provider fails during the handshake, and `ask` reports
`Network interrupted · transport` until it reaches its retry limit.

Name the CA's PEM file and `trogonai-agent` trusts it as well as the bundled
roots:

```sh
TROGONAI_AGENT_EXTRA_CA_FILE=/path/to/proxy-ca.pem trogonai-agent ask "Say hello"
```

## Which variable is read

1. `TROGONAI_AGENT_EXTRA_CA_FILE`, when it is set.
2. Otherwise `SSL_CERT_FILE`, which curl, git and Python already read, and which
   environments that intercept TLS usually set already.

Set `TROGONAI_AGENT_EXTRA_CA_FILE` to an empty value to ignore both and trust
only the bundled roots.

The file may hold one certificate or a whole bundle, up to 1024 certificates,
such as a system `ca-certificates.crt`. Text outside the `BEGIN CERTIFICATE` /
`END CERTIFICATE` blocks is ignored.

## What the file can and cannot change

- Trust is only ever added. The bundled public roots stay trusted whatever the
  file holds, so a stray `SSL_CERT_FILE` cannot remove public trust.
- Certificate and hostname verification are never turned off.
- Every certificate must be a CA certificate (`basicConstraints` with
  `CA:TRUE`). A server's own certificate is refused, so the file cannot pin a
  single server.
- A file that cannot be read, holds no certificate, or holds one that is not a
  valid CA certificate stops startup. The message names the variable and the
  file:

  ```text
  trogonai-agent: SSL_CERT_FILE: extra CA file /etc/ssl/proxy.pem: no PEM certificates found
  ```

  `trogonai-agent` never falls back to running with fewer roots than the file
  asked for.

The roots apply to native HTTP: model providers, authentication, model
catalogs, MCP over HTTP, and web requests. They also apply to the Docker
execution backend's egress proxy, which makes upstream HTTPS requests on behalf
of isolated commands from the host. Inside the container, commands still trust
only the proxy's own per-run CA; the extra file is never copied into the guest.
See [Isolated command egress policy](/reference/harness/egress#upstream-trust).

## Check what is trusted

`trogonai-agent doctor` reports the roots in use:

```text
[ok] tls-roots: bundled public roots plus 1 extra root from /path/to/proxy-ca.pem (TROGONAI_AGENT_EXTRA_CA_FILE)
```

When no variable names a file, the check reads `bundled public roots only`.
