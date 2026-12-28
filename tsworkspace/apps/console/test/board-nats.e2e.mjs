import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http';

import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-node';
import { connect } from '@nats-io/transport-node';
import { createNatsTransport } from '@trogonstack/connect-nats';
import { createJiti } from 'jiti';

import { boardNatsRoutes } from '../server/dist/board-nats.js';
import { boardGateway, boardMethods } from '../src/server/board-gateway.ts';

const { board } = await createJiti(import.meta.url).import('@trogonai/proto');
const { BOARD_ID: boardId, BOARD_OWNER, BOARD_PENDING, NATS_URL } = process.env;
assert.ok(boardId && BOARD_OWNER && BOARD_PENDING && NATS_URL, 'Run mise run check:board-connect-nats');

const connection = await connect({ servers: NATS_URL, reconnect: false });
try {
  const transport = createNatsTransport({
    connection,
    allowedHeaders: ['authorization', 'Board-Stream-End'],
    timeoutMs: 5_000,
  });
  const client = createClient(board.BoardService, transport);
  const headers = { authorization: `Bearer ${BOARD_OWNER}` };
  const created = await client.mutateBoard({ boardId, action: { case: 'createName', value: 'Interop' } }, { headers });
  const receipt = await client.writeMessage(
    {
      boardId,
      action: { case: 'post', value: { channel: 'dev/check', content: { markdown: 'hello @owner' } } },
    },
    { headers },
  );
  const snapshot = await client.getBoard({ boardId }, { headers });
  assert.equal(snapshot.id, boardId);
  assert.deepEqual(snapshot.channels, ['dev/check']);

  function pendingChange(error) {
    assert.ok(error instanceof ConnectError);
    assert.equal(error.code, Code.FailedPrecondition);
    const [change] = error.findDetails(board.PendingAuthorizationChangeSchema);
    assert.ok(change, 'Expected a PendingAuthorizationChange detail');
    assert.equal(change.changeId, 18_446_744_073_709_551_615n);
    return true;
  }
  await assert.rejects(
    client.getBoard({ boardId }, { headers: { authorization: `Bearer ${BOARD_PENDING}` } }),
    pendingChange,
  );

  await assert.rejects(Array.fromAsync(client.tail({ boardId })), (error) => {
    assert.ok(error instanceof ConnectError);
    assert.equal(error.code, Code.Unauthenticated);
    assert.equal(error.metadata.get('Board-Stream-End'), 'true');
    return true;
  });

  let session = BOARD_PENDING;
  const gateway = boardGateway({
    upstream: new URL('http://127.0.0.1:1'),
    credentials: 'oidc',
    sessionToken: async () => session,
    nats: {
      routes: boardNatsRoutes(connection, boardMethods, { inboxPrefix: '_INBOX.test', tail: true }),
      close: () => connection.close(),
    },
    sameOrigin: (req) => req.headers.origin === 'https://console.example.test',
  });
  const server = createServer((req, res) => {
    if (!gateway.handle(req, res)) res.writeHead(404).end();
  }).listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    const viaConsole = createClient(
      board.BoardService,
      createConnectTransport({
        baseUrl: 'http://127.0.0.1:' + server.address().port,
        httpVersion: '1.1',
        useBinaryFormat: true,
        defaultTimeoutMs: 80_000,
      }),
    );
    const options = { headers: { origin: 'https://console.example.test', authorization: 'untrusted' } };
    await assert.rejects(viaConsole.getBoard({ boardId }, options), pendingChange);
    session = BOARD_OWNER;
    assert.equal((await viaConsole.getBoard({ boardId }, options)).id, boardId);
    // Board ends the feed after 60 seconds. Consume the terminator even after receiving the expected event.
    const query = { boardId, after: created.cursor, filter: { mention: 'owner' } };
    let end;
    const direct = client.tail(query, {
      headers,
      timeoutMs: 75_000,
      onTrailer: (trailers) => {
        end = trailers.get('Board-Stream-End');
      },
    });
    const forwarded = viaConsole.tail(query, options);
    for (const events of await Promise.all([Array.fromAsync(direct), Array.fromAsync(forwarded)])) {
      assert.deepEqual(
        events.map((event) => event.cursor),
        [receipt.cursor],
      );
    }
    assert.equal(end, 'true');
  } finally {
    await server[Symbol.asyncDispose]();
  }
} finally {
  await connection.close();
}
