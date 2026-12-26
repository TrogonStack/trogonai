# Resolve your first NATS subject

Use the workspace's Echo service fixture to see what a client would publish.
You need a checkout with the TypeScript workspace dependencies installed.
This exercise runs locally without a NATS connection.

## Build the package

From the repository root, run the following commands in one shell.

```sh
cd tsworkspace/packages/connect-nats
mise exec -- pnpm build
```

## Resolve the same method with different settings

Run this in the package directory. The fixture supplies a protobuf descriptor
for `example.echo.v1.EchoService`. Disabling its annotations lets you choose
the layout in TypeScript.

```sh
mise exec -- node --input-type=module <<'JS'
import { resolveSubject, selectEncoding, validateRoutes } from '@trogonstack/connect-nats';
import { fixture } from './tests/fixture.mjs';

const EchoService = fixture({ annotated: false });
const say = EchoService.method.say;
const routing = { subjectPrefix: 'example.echo.v1' };
validateRoutes([EchoService], routing);
console.log(resolveSubject(say, routing));
console.log(resolveSubject(say, { subjectPrefix: 'api.v1' }));
console.log(resolveSubject(say, { defaultLayout: 'package-method' }));
console.log(selectEncoding(EchoService));
JS
```

You should see the following output.

```text
example.echo.v1.EchoService.Say
api.v1.EchoService.Say
example.echo.v1.Say
application/protobuf
```

Changing the prefix keeps `EchoService` in the subject. Switching to the
package layout gives you `example.echo.v1.Say`. The method keeps its
original spelling in both layouts.

[How RPC names map to subjects](../explanation/subject-names.md)
