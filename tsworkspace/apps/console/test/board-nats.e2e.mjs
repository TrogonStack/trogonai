import assert from 'node:assert/strict';

import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { connect } from '@nats-io/transport-node';
import { createNatsTransport } from '@trogonstack/connect-nats';
import { createJiti } from 'jiti';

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

  await assert.rejects(
    client.getBoard({ boardId }, { headers: { authorization: `Bearer ${BOARD_PENDING}` } }),
    (error) => {
      assert.ok(error instanceof ConnectError);
      assert.equal(error.code, Code.FailedPrecondition);
      const [change] = error.findDetails(board.PendingAuthorizationChangeSchema);
      assert.ok(change, 'Expected a PendingAuthorizationChange detail');
      assert.equal(change.changeId, 18_446_744_073_709_551_615n);
      return true;
    },
  );

  await assert.rejects(Array.fromAsync(client.tail({ boardId })), (error) => {
    assert.ok(error instanceof ConnectError);
    assert.equal(error.code, Code.Unauthenticated);
    assert.equal(error.metadata.get('Board-Stream-End'), 'true');
    return true;
  });

  // Board ends the feed after 60 seconds. Consume the terminator, even after receiving the expected event.
  let end;
  const events = await Array.fromAsync(
    client.tail(
      { boardId, after: created.cursor, filter: { mention: 'owner' } },
      {
        headers,
        timeoutMs: 75_000,
        onTrailer: (trailers) => {
          end = trailers.get('Board-Stream-End');
        },
      },
    ),
  );
  assert.deepEqual(
    events.map((event) => event.cursor),
    [receipt.cursor],
  );
  assert.equal(end, 'true');
} finally {
  await connection.close();
}
