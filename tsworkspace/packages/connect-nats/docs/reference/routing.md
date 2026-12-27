# NATS subject routing

`resolveSubject(method, options?)` returns one literal NATS subject for a protobuf method descriptor.
`validateRoutes(services, options?)` checks every method in the supplied services and rejects collisions between distinct methods.
Both functions are exported by `@trogonstack/connect-nats`.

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

- A method's `endpoint_subjects` entry replaces the entire derived subject.
- Otherwise the service's `subject_layouts` entry selects the layout.
- An empty or unspecified layout uses `defaultLayout`. This also covers services without `trogon.nats.micro.v1alpha1` annotations.
- This binding accepts at most one entry in each list. Multiple entries or an unknown layout fail validation even when a method has an override.

## Responder compatibility

`validateRoutes` checks local descriptors only. Before deployment, compare
`resolveSubject` with the subject each responder advertises for that method
in NATS Services discovery, for example `$SRV.INFO.EchoService`.

In Rust, `grpc-nats-micro`'s `ServiceBinding::with_method` derives
`echo.v1.EchoService.Say` for the prefix `echo.v1`. The default TypeScript
layout matches with `subjectPrefix: 'echo.v1'`. A descriptor that selects
`example.echo.v1.Say` or `echo.say` requires a matching subscription or
subject mapping. Changing the prefix has no effect on either route.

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
