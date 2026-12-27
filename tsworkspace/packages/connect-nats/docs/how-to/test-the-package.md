# Run the package tests

From a repository checkout with TypeScript workspace dependencies installed,
run this command at the repository root.

```sh
mise exec -- pnpm --dir tsworkspace --filter @trogonstack/connect-nats test
```

The command builds the package and runs the Node test suite. It starts
temporary loopback NATS servers and exercises TCP, WebSocket, native
micro discovery and stock HTTP/2 clients. A successful run reports zero
failures and shuts down the test servers.
