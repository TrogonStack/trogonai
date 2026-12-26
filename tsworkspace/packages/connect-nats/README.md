# @trogonstack/connect-nats

Use protobuf descriptors to route RPCs to native NATS micro endpoints.
The package reads the published `trogon.nats.micro.v1alpha1` options and works
with unannotated services too.

```ts
import { resolveSubject, selectEncoding, validateRoutes } from '@trogonstack/connect-nats';

const routing = { subjectPrefix: 'api.v1' };
validateRoutes([EchoService], routing);
const subject = resolveSubject(EchoService.method.say, routing);
const encoding = selectEncoding(EchoService);
```

| Descriptor setting                                     | Subject for `example.echo.v1.EchoService/Say` |
| ------------------------------------------------------ | --------------------------------------------- |
| `PREFIX_SERVICE_METHOD` with `subjectPrefix: 'api.v1'` | `api.v1.EchoService.Say`                      |
| `PACKAGE_METHOD`                                       | `example.echo.v1.Say`                         |
| Method with `endpoint_subjects: ["echo.say"]`          | `echo.say`                                    |

An empty or unspecified `subject_layouts` uses `defaultLayout`, which defaults
to `'prefix-service-method'`. Choose `'package-method'` for package routing.
Explicit method subjects replace the derived route. Both lists allow at most
one entry in this binding. Ambiguous options, illegal subjects and collisions
fail validation. A caller publishes to exactly one subject.

For a custom RPC adapter, import the wire helpers from `@trogonstack/connect-nats`.
Use `encode` and `decode` with the method's message descriptors and the
selected encoding. `filterHeaders`, `toNatsHeaders` and `fromNatsHeaders`
apply the metadata allowlist. `writeError` encodes a `ConnectError` as a NATS
micro error with a complete `google.rpc.Status`. Call `readError` before decoding
an output message. It uses the error reply's declared `Content-Type` and falls
back to the request encoding only when the header is missing. An unknown or
repeated content type returns `Code.DataLoss`.

The default `subjectLimits` are 2 to 16 tokens and 256 UTF-8 bytes. These are
local policy. Deployments can set `minTokens`, `maxTokens` and `maxBytes`
inside that option. Use a short literal subject for long names.
