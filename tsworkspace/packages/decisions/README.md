# Decision receipts

Use this private Node package with the standalone TrogonAI Responses gateway.
Follow the [gateway setup and refund example](../../../rsworkspace/crates/provider/trogon-provider-gateway/README.md#get-a-signed-decision-receipt)
to provision an independent verification key.

```ts
import { createDecision, verifyDecision } from '@trogonai/decisions';

const evidence = await createDecision(gateway, {
  model,
  input: 'Should we refund the duplicate charge on order 42?',
  store: false,
  stream: true,
});

const statement = verifyDecision(evidence, gateway.publicKey);
```

- `gateway` supplies the loopback port, bearer, connectionSha256 and publicKey.
  Load these from trusted configuration. The client supports one text answer.
- `createDecision` verifies the statement against this invocation. The returned
  `bundle` contains the exact plaintext request and final output. Protect both
  when storing or sharing the JSON.
- `verifyDecision` works offline and throws on failure. Check the signed
  statement against your expected case and actor before relying on it.
  A recommendation does not authorize a refund.

Build and run the CLI from this directory with workspace dependencies installed.

```sh
mise exec -- pnpm build
node dist/cli.js verify refund.json "$DECISION_PUBLIC_KEY"
```
