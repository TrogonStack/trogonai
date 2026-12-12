import assert from 'node:assert/strict';

import { WebSocketServer } from 'ws';

export function installNetworkRelay(server, reject) {
  const relay = new WebSocketServer({ server });
  const sockets = new Set();
  const closed = Promise.withResolvers();
  const visits = [];
  const destinations = [];
  const requests = [];
  relay.on('error', reject);
  relay.on('connection', (ws, request) => {
    sockets.add(ws);
    ws.on('close', () => {
      sockets.delete(ws);
      if (visits.length === 3 && sockets.size === 0) closed.resolve();
    });
    ws.on('error', reject);
    visits.push(request.url);
    ws.send(Buffer.from([3, 0, 0, 0, 0, 8, 0, 0, 0]));
    let stream;
    let http = '';
    ws.on('message', (message, binary) => {
      try {
        assert.equal(binary, true);
        assert.equal(request.url, '/relay/allowed', 'a denied guest sent bytes to the relay');
        const kind = message[0],
          id = message.readUInt32LE(1);
        if (kind === 1) {
          assert.equal(stream, undefined);
          assert.notEqual(id, 0);
          assert.equal(message[5], 1);
          destinations.push([message.subarray(8).toString(), message.readUInt16LE(6)]);
          stream = id;
        } else {
          assert.equal(id, stream);
          if (kind === 4) return;
          assert.equal(kind, 2);
          http += message.subarray(5).toString();
          if (http.includes('\r\n\r\n')) {
            requests.push(http);
            const response = Buffer.concat([
              message.subarray(0, 5),
              Buffer.from('HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nnet-proof-ok'),
            ]);
            ws.send(response);
            const end = Buffer.from([4, 0, 0, 0, 0, 2]);
            end.writeUInt32LE(stream, 1);
            ws.send(end);
          }
        }
      } catch (error) {
        reject(error);
      }
    });
  });
  return {
    async check() {
      const timer = setTimeout(() => closed.reject(new Error('Guest relay connections stayed open')), 5000);
      try {
        await closed.promise;
      } finally {
        clearTimeout(timer);
      }
      assert.deepEqual(visits, ['/relay/allowed', '/relay/address', '/relay/port']);
      assert.deepEqual(destinations, [['fixture.test', 8080]]);
      assert.deepEqual(requests, ['GET /fixture HTTP/1.1\r\nHost: fixture.test:8080\r\nConnection: close\r\n\r\n']);
    },
    close() {
      for (const ws of sockets) ws.terminate();
      relay.close();
    },
  };
}
