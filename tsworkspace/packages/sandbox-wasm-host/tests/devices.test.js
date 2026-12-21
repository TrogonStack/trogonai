import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';

import { resolveAsset } from '../src/asset.js';
import { GuestNetwork } from '../src/network.js';

test('OPFS cache validates a pinned file on both fill and reuse', async (t) => {
  const files = new Map();
  const directory = {
    async getFileHandle(key, options) {
      if (!files.has(key) && !options?.create) throw new DOMException('missing', 'NotFoundError');
      return {
        async getFile() {
          return files.get(key);
        },
        async createWritable() {
          let content;
          return {
            async write(blob) {
              content = blob;
            },
            async close() {
              files.set(key, content);
            },
            async abort() {},
          };
        },
      };
    },
  };
  Object.defineProperty(navigator, 'storage', {
    configurable: true,
    value: {
      async getDirectory() {
        return {
          async getDirectoryHandle() {
            return directory;
          },
        };
      },
    },
  });
  t.after(() => {
    delete navigator.storage;
  });
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response('asset'));
  const ref = {
    url: 'https://assets.example/fixture',
    byteLength: 5,
    sha256: createHash('sha256').update('asset').digest('hex'),
  };
  assert.equal(await (await resolveAsset(ref)).text(), 'asset');
  assert.equal(await (await resolveAsset({ ...ref, url: 'https://offline.example/fixture' })).text(), 'asset');
  assert.equal(fetch.mock.callCount(), 1);
  files.set(ref.sha256, new Blob(['wrong']));
  fetch.mock.mockImplementation(async () => new Response('wrong'));
  await assert.rejects(resolveAsset(ref), /integrity/);
  assert.equal(fetch.mock.callCount(), 2);
});

function encode(kind, id, payload) {
  const data = new Uint8Array(5 + payload.length);
  data[0] = kind;
  new DataView(data.buffer).setUint32(1, id, true);
  data.set(payload, 5);
  return data;
}

function connect(id, host, port) {
  return encode(1, id, [1, port & 255, port >> 8, ...new TextEncoder().encode(host)]);
}

test('guest routes require an exact TCP grant before relay bytes leave the worker', async (t) => {
  const relayed = [],
    incoming = [],
    returned = [];
  class Socket {
    static OPEN = 1;
    readyState = 1;
    bufferedAmount = 0;
    constructor() {
      queueMicrotask(() => this.onmessage({ data: encode(3, 0, [2, 0, 0, 0]).buffer }));
    }
    send(packet) {
      relayed.push(packet);
    }
    close() {
      this.readyState = 3;
      this.onclose?.();
    }
  }
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'WebSocket');
  Object.defineProperty(globalThis, 'WebSocket', { configurable: true, value: Socket });
  t.after(() => Object.defineProperty(globalThis, 'WebSocket', previous));
  const memory = new WebAssembly.Memory({ initial: 1 });
  const api = {
    memory,
    vm_net_set_connected() {},
    vm_net_wisp_ptr() {
      return 128;
    },
    vm_net_drain_wisp() {
      const next = incoming.shift();
      if (!next) return 0;
      new Uint8Array(memory.buffer, 128, next.length).set(next);
      return next.length;
    },
    vm_net_stream_rx_room() {
      return 16384;
    },
  };
  const net = await GuestNetwork.open(api, (p) => returned.push(p), {
    relay: { url: 'wss://relay.example', destinations: [{ host: 'granted.example', port: 443 }] },
    mirror: new Map([['/pkg', new Blob(['fixture'])]]),
  });
  t.after(() => net.close());
  incoming.push(
    connect(1, 'ungranted.example', 443),
    connect(2, 'granted.example', 444),
    connect(3, 'granted.example', 443),
    connect(4, '10.0.2.2', 8080),
  );
  await net.tick();
  assert.equal(relayed.length, 1);
  assert.equal(relayed[0][1], 3);
  assert.deepEqual(
    returned.filter((f) => f[0] === 4).map((f) => f[1]),
    [1, 2],
  );
  incoming.push(encode(2, 4, new TextEncoder().encode('GET /pkg HTTP/1.1\r\nHost: mirror\r\n\r\n')));
  for (let i = 0; i < 5; i++) await net.tick();
  const response = Buffer.concat(returned.filter((f) => f[0] === 2 && f[1] === 4).map((f) => f.subarray(5))).toString();
  assert.match(response, /HTTP\/1.1 200 OK/);
  assert.ok(response.endsWith('fixture'));
  assert.equal(relayed.length, 1);
});
