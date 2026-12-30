import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http';

import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createConnectTransport } from '@connectrpc/connect-node';
import { RequestError } from '@nats-io/nats-core';
import { connect } from '@nats-io/transport-node';
import { createNatsTransport, resolveSubjects } from '@trogonstack/connect-nats';
import { createJiti } from 'jiti';

import { boardNatsRoutes } from '../server/dist/board-nats.js';
import { boardGateway, boardMethods } from '../src/server/board-gateway.ts';

const { board } = await createJiti(import.meta.url).import('@trogonai/proto');
const { BOARD_ID: boardId, BOARD_OWNER, BOARD_PENDING, NATS_URL } = process.env;
assert.ok(boardId && BOARD_OWNER && BOARD_PENDING && NATS_URL, 'Run mise run check:board-connect-nats');

const connection = await connect({ servers: NATS_URL, reconnect: false });
try {
  const packageName = 'trogonai.board.v1alpha1';
  const serviceName = `${packageName}.BoardService`;
  for (const selectSubject of [undefined, () => `${serviceName}.Undeclared`]) {
    const invalid = createClient(
      board.BoardService,
      createNatsTransport({ connection, selectSubject, timeoutMs: 5_000 }),
    );
    await assert.rejects(invalid.getBoard({ boardId }), (error) => {
      assert.ok(error instanceof ConnectError);
      assert.equal(error.code, Code.InvalidArgument);
      return true;
    });
    assert.equal(connection.stats().outMsgs, 0);
  }

  const info = (await connection.request('$SRV.INFO.BoardService')).json();
  const expected = board.BoardService.methods.flatMap((method) => resolveSubjects(method));
  assert.deepEqual(info.endpoints.map(({ subject }) => subject).sort(), expected.sort());

  // Probe before subscribing to the wildcard so the observer cannot mask a missing responder.
  await assert.rejects(
    connection.request(`${serviceName}.NarrowHandle`),
    (error) => error instanceof RequestError && error.isNoResponders(),
  );

  const inboxPrefix = '_INBOX.test';
  const directRequests = [];
  const consoleRequests = [];
  // The reply prefix identifies the caller even when both Tail streams are running.
  connection.subscribe(`${packageName}.>`, {
    callback(error, message) {
      assert.ifError(error);
      const requests = message.reply?.startsWith(`${inboxPrefix}.`) ? consoleRequests : directRequests;
      requests.push(message.subject);
    },
  });
  async function expectRequests({ direct = [], forwarded = [] }) {
    await connection.flush();
    assert.deepEqual(directRequests.splice(0), direct);
    assert.deepEqual(consoleRequests.splice(0), forwarded);
  }

  const transport = createNatsTransport({
    connection,
    selectSubject: (method, subjects) => (subjects.length > 1 ? `${serviceName}.${method.name}` : undefined),
    allowedHeaders: ['authorization', 'Board-Stream-End'],
    timeoutMs: 5_000,
  });
  const client = createClient(board.BoardService, transport);
  await assert.rejects(
    client.narrowHandle({ boardId }),
    (error) => error instanceof ConnectError && error.code === Code.Unauthenticated,
  );
  await expectRequests({ direct: [`${packageName}.NarrowHandle`] });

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
  await expectRequests({
    direct: [`${serviceName}.MutateBoard`, `${serviceName}.WriteMessage`, `${serviceName}.GetBoard`],
  });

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
  await expectRequests({ direct: [`${serviceName}.GetBoard`, `${serviceName}.Tail`] });

  let session = BOARD_PENDING;
  const gateway = boardGateway({
    upstream: new URL('http://127.0.0.1:1'),
    credentials: 'oidc',
    sessionToken: async () => session,
    nats: {
      routes: boardNatsRoutes(connection, boardMethods, { inboxPrefix, tail: true }),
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
    const forwardedSnapshot = await viaConsole.getBoard({ boardId }, options);
    assert.equal(forwardedSnapshot.id, snapshot.id);
    assert.deepEqual(forwardedSnapshot.channels, snapshot.channels);
    await expectRequests({ forwarded: [`${packageName}.GetBoard`, `${packageName}.GetBoard`] });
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
    await expectRequests({ direct: [`${serviceName}.Tail`], forwarded: [`${packageName}.Tail`] });
  } finally {
    await server[Symbol.asyncDispose]();
  }
} finally {
  await connection.close();
}
