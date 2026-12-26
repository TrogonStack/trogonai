# How an RPC name becomes a NATS subject

The protobuf definition gives the RPC a package (`example.echo.v1`), a service
(`EchoService`) and a method (`Say`). Each transport uses those names to
build an address.

## Where the slash comes from

A Connect or gRPC client sends the request to the HTTP path
`/example.echo.v1.EchoService/Say`. The slash before `Say` separates the
fully qualified service name from the method in that path.

NATS uses dots to separate subject tokens. The resolver reads `Say` from
the method descriptor and uses it as the final token in both derived layouts.
The JavaScript call is spelled `client.say()`. Its lowercase spelling only
affects the client API.

## Who chooses the namespace

With `PREFIX_SERVICE_METHOD`, the application supplies the namespace. A prefix
of `api.v1` produces `api.v1.EchoService.Say` because the resolver uses the
short service name. A prefix of `example.echo.v1` keeps the full protobuf
name visible in `example.echo.v1.EchoService.Say`.

With `PACKAGE_METHOD`, the package supplies the namespace. The subject is
`example.echo.v1.Say`. If two services in that package both define `Say`,
they would publish to the same subject. An explicit method override such
as `echo.say` gives one endpoint a distinct address and can also shorten
a long subject.

[Subject layout and validation rules](../reference/routing.md)
