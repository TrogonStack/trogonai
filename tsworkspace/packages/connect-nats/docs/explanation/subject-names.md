# How an RPC name becomes a NATS subject

The protobuf definition gives the RPC a package (`example.echo.v1`), a service
(`EchoService`) and a method (`Say`). The JavaScript client calls
`client.say()`, but the address uses the protobuf spelling `Say`.

## Why the method gets its own NATS token

Connect and gRPC use `/` to separate the service and method in the HTTP path
`/example.echo.v1.EchoService/Say`. NATS splits subjects on dots. Both
derived layouts put a dot before `Say` so subscriptions and permission rules
can match the method independently.

In NATS, `*` matches exactly one whole token. With `PREFIX_SERVICE_METHOD`
and the prefix `example.echo.v1`, the service and method each have a token.

| Subscription or permission pattern | Matches                                |
| ---------------------------------- | -------------------------------------- |
| `example.echo.v1.EchoService.Say`  | Only `Say` on `EchoService`            |
| `example.echo.v1.EchoService.*`    | Every method on `EchoService`          |
| `example.echo.v1.*.Say`            | `Say` on any service under this prefix |

An explicit `endpoint_subjects` override can still use
`example.echo.v1.EchoService/Say`. An exact subscription works, but NATS
treats `EchoService/Say` as one token. The pattern `example.echo.v1.*`
matches the entire token, so it cannot select just the service or just the
method.

## Who chooses the namespace

With `PREFIX_SERVICE_METHOD`, the resolver uses each service's protobuf
package as the default prefix. This gives `example.echo.v1.EchoService.Say`
without extra configuration. Services with the same name in different
packages keep distinct subjects.

If a deployment uses a different namespace, set `subjectPrefix` on both
sides. For example, `api.v1` replaces the package and produces
`api.v1.EchoService.Say`. A service without a protobuf package needs an
explicit prefix for this layout.

With `PACKAGE_METHOD`, the package supplies the namespace. The subject is
`example.echo.v1.Say`. If two services in that package both define `Say`,
they would publish to the same subject. An explicit method override such
as `echo.say` gives one endpoint a distinct address and can also shorten
a long subject.

[Subject layout and validation rules](../reference/routing.md)
