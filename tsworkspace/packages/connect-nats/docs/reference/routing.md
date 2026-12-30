# NATS subject routing

`@trogonstack/connect-nats` exports these routing helpers.

- `resolveSubjects(method, options?)` returns every distinct subject the responder will register for a method.
- `resolveSubject(method, options?)` selects one subject for a client to publish to.
- `validateRoutes(services, options?)` checks all candidates across the supplied services for invalid subjects and collisions between distinct methods. It does not select a client route.

## Subject layouts

The examples use protobuf package `example.echo.v1`, service `EchoService` and method `Say`.

| Layout or override      | Input                             | NATS publish subject              |
| ----------------------- | --------------------------------- | --------------------------------- |
| `PREFIX_SERVICE_METHOD` | No routing options                | `example.echo.v1.EchoService.Say` |
| `PREFIX_SERVICE_METHOD` | `subjectPrefix: 'api.v1'`         | `api.v1.EchoService.Say`          |
| `PACKAGE_METHOD`        | Package from the descriptor       | `example.echo.v1.Say`             |
| Method override         | `endpoint_subjects: ["echo.say"]` | `echo.say`                        |

The service and method names retain their protobuf case.
`PREFIX_SERVICE_METHOD` joins the prefix, short service name and method name.
The prefix defaults to the service's protobuf package. An explicit
`subjectPrefix` replaces the package and must be nonempty.
`PACKAGE_METHOD` joins the protobuf package and method name. It requires a package.

## Selection rules

- A nonempty method `endpoint_subjects` list replaces all routes derived from the service.
- Otherwise each entry in `subject_layouts` contributes a subject. An empty list or an `UNSPECIFIED` entry uses `defaultLayout`. This also covers services without `trogon.nats.micro.v1alpha1` annotations.
- Unknown layouts fail validation even when a method has an override. Every literal subject must pass validation.
- Repeated subjects collapse to one route per method. Candidate order has no routing significance.
- For every client-streaming or bidirectional route, `{methodSubject}._rpc.*` is reserved for the stream. A method cannot also bind an RPC endpoint within that namespace.

## Client selection

`ClientRoutingOptions` extends `RoutingOptions` with `selectSubject(method, subjects)`.
The callback receives the protobuf method descriptor and a frozen list of candidate strings.
It must return a listed subject, or `undefined` to use the only candidate.
With multiple candidates, a missing selection raises `Code.InvalidArgument` before publication.
An unlisted choice fails even when the method has only one candidate.

For example, a method with `endpoint_subjects: ["echo.say", "legacy.echo.say"]`
accepts calls on both subjects. A transport can choose `echo.say` for that RPC
and rely on automatic selection for methods with a single route.

```ts
const transport = createNatsTransport({
  connection,
  selectSubject(method) {
    if (method === EchoService.method.say) return 'echo.say';
  },
});
```

The transport caches each choice on first use. The HTTP gateway makes the
selection when registering each allowlisted method. Both open an RPC on
one method subject. [Streaming input](wire.md#multi-input-streams) uses
the selected subject as the prefix for its per-call messages.

## Responder compatibility

`validateRoutes` checks local descriptors only. Before deployment, compare
`resolveSubjects` with the subjects each responder advertises for that method
in NATS Services discovery, for example `$SRV.INFO.EchoService`.

For a Rust `grpc-nats-micro` responder using `echo.v1.EchoService.Say`,
the default TypeScript layout matches with `subjectPrefix: 'echo.v1'`.
Changing the prefix has no effect on package-method or literal subjects.

## RoutingOptions

| Option                    | Default                   | Constraint                                                                       |
| ------------------------- | ------------------------- | -------------------------------------------------------------------------------- |
| `subjectPrefix`           | Protobuf package          | Required for prefix-based routes without a package. May contain multiple tokens. |
| `defaultLayout`           | `'prefix-service-method'` | Also accepts `'package-method'`.                                                 |
| `subjectLimits.minTokens` | `2`                       | Positive safe integer no greater than `maxTokens`.                               |
| `subjectLimits.maxTokens` | `16`                      | Positive safe integer.                                                           |
| `subjectLimits.maxBytes`  | `256`                     | Positive safe integer. Counts UTF-8 bytes.                                       |

These limits apply locally. Broker limits apply separately. Empty tokens, whitespace, control characters and wildcards (`*` or `>`) are invalid.
Invalid routes and collisions raise `ConnectError` with `Code.InvalidArgument`.

[How RPC names map to subjects](../explanation/subject-names.md)
