import { resolveAsset } from './asset.js';

const decoder = new TextDecoder('utf-8', { fatal: true });
const encoder = new TextEncoder();
const windowBytes = 1 << 20;
const mirrorHost = '10.0.2.2';
const mirrorPort = 8080;

function frame(kind, id, bytes) {
  const packet = new Uint8Array(5 + bytes.length);
  packet[0] = kind;
  new DataView(packet.buffer).setUint32(1, id, true);
  packet.set(bytes, 5);
  return packet;
}

function parse(packet) {
  if (packet.length < 5 || packet.length > 65536) throw new RangeError('Invalid network frame');
  const view = new DataView(packet.buffer, packet.byteOffset, packet.byteLength);
  return { kind: packet[0], id: view.getUint32(1, true), bytes: packet.subarray(5) };
}

function relayAddress(input) {
  const url = new URL(input);
  const local = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
  if ((url.protocol !== 'wss:' && !(local && url.protocol === 'ws:')) || url.username || url.password || url.hash) {
    throw new TypeError('Invalid network relay URL');
  }
  return url;
}

export function validMirrorPath(path) {
  return (
    typeof path === 'string' &&
    path.startsWith('/') &&
    path
      .slice(1)
      .split('/')
      .every((segment) => /^[\w.+-]+$/.test(segment) && segment !== '.' && segment !== '..')
  );
}

export class GuestNetwork {
  #api;
  #send;
  #socket;
  #allowed = new Set();
  #files;
  #streams = new Map();
  #credits = 0;
  #closed = false;

  static async open(api, send, grants) {
    const network = new GuestNetwork(api, send, grants);
    try {
      if (grants.relay) await network.#openRelay(relayAddress(grants.relay.url));
      api.vm_net_set_connected(1);
      send(frame(3, 0, [1, 0, 0, 0]));
      return network;
    } catch (error) {
      network.close();
      throw error;
    }
  }

  constructor(api, send, grants) {
    this.#api = api;
    this.#send = send;
    this.#files = new Map(grants.mirror ?? []);
    for (const path of this.#files.keys())
      if (!validMirrorPath(path)) throw new TypeError('Invalid package mirror path');
    if (grants.relay) {
      for (const grant of grants.relay.destinations) {
        if (
          typeof grant.host !== 'string' ||
          !/^[a-z0-9.-]+$/i.test(grant.host) ||
          !Number.isInteger(grant.port) ||
          grant.port < 1 ||
          grant.port > 65535
        ) {
          throw new TypeError('Invalid relay destination grant');
        }
        this.#allowed.add(grant.host.toLowerCase() + ':' + grant.port);
      }
    }
  }

  #openRelay(url) {
    // codeql[js/client-side-request-forgery] The caller explicitly grants this relay endpoint through the private dedicated worker; guest destinations require separate exact grants.
    const ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    this.#socket = ws;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('Relay handshake timed out')), 10000);
      ws.onmessage = ({ data }) => {
        try {
          if (!(data instanceof ArrayBuffer)) throw new TypeError('Invalid relay message');
          const packet = new Uint8Array(data);
          const { kind, id, bytes } = parse(packet);
          if (kind === 3 && id === 0 && bytes.length === 4) {
            this.#credits = Math.min(64, new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true));
            clearTimeout(timer);
            resolve();
            return;
          }
          const stream = this.#streams.get(id);
          if (stream?.kind !== 'relay') return;
          if (kind === 3 && bytes.length === 4) this.#send(packet);
          else if (kind === 2 && !stream.ended && stream.buffered + bytes.length <= windowBytes) {
            if (bytes.length) {
              stream.queue.push(bytes);
              stream.buffered += bytes.length;
            }
          } else if (kind === 4 && bytes.length === 1) stream.ended = bytes[0];
          else this.#retire(id, 0x49);
        } catch {
          ws.close();
        }
      };
      ws.onerror = () => ws.close();
      ws.onclose = () => {
        clearTimeout(timer);
        reject(new Error('Relay disconnected during handshake'));
        if (!this.#closed) for (const stream of this.#streams.values()) if (stream.kind === 'relay') stream.ended = 3;
      };
    });
  }

  #retire(id, reason) {
    const stream = this.#streams.get(id);
    this.#streams.delete(id);
    const ended = frame(4, id, [reason]);
    if (stream?.kind === 'relay' && this.#socket?.readyState === WebSocket.OPEN) this.#socket.send(ended);
    this.#send(ended);
  }

  #guest(packet) {
    const { id, kind, bytes } = parse(packet);
    if (!id) return;
    const stream = this.#streams.get(id);
    if (kind === 1) {
      if (stream || this.#streams.size >= 32 || bytes.length < 4 || bytes[0] !== 1) {
        this.#retire(id, 0x48);
        return;
      }
      const port = bytes[1] | (bytes[2] << 8);
      const host = decoder.decode(bytes.subarray(3)).toLowerCase();
      if (host === mirrorHost && port === mirrorPort && this.#files.size) {
        this.#streams.set(id, { kind: 'mirror', request: '', queue: [], buffered: 0 });
      } else if (this.#allowed.has(host + ':' + port) && this.#socket?.readyState === WebSocket.OPEN) {
        this.#streams.set(id, { kind: 'relay', queue: [], buffered: 0 });
        this.#socket.send(packet);
        const credit = new Uint8Array(4);
        new DataView(credit.buffer).setUint32(0, this.#credits, true);
        this.#send(frame(3, id, credit));
      } else this.#retire(id, 0x48);
      return;
    }
    if (!stream) return;
    if (kind === 4) {
      this.#streams.delete(id);
      if (stream.kind === 'relay' && this.#socket?.readyState === WebSocket.OPEN) this.#socket.send(packet);
      return;
    }
    if (kind !== 2) return;
    if (stream.kind === 'relay') {
      if (this.#socket?.readyState !== WebSocket.OPEN || this.#socket.bufferedAmount > windowBytes)
        this.#retire(id, 0x49);
      else this.#socket.send(packet);
    } else {
      if (stream.answering || bytes.length + stream.request.length > 8192) {
        this.#retire(id, 0x48);
        return;
      }
      stream.request += decoder.decode(bytes);
      if (stream.request.includes('\r\n\r\n')) {
        stream.answering = true;
        this.#answer(stream).catch(() => {
          if (this.#streams.get(id) === stream) this.#retire(id, 3);
        });
      } else this.#send(frame(3, id, [1, 0, 0, 0]));
    }
  }

  async #answer(stream) {
    const parts = /^(GET|HEAD) ([^ ]+) HTTP\/1\.[01]\r\n/.exec(stream.request);
    const asset = parts && validMirrorPath(parts[2]) && this.#files.get(parts[2]);
    const body = asset ? await resolveAsset(asset) : new Blob([]);
    const status = asset ? '200 OK' : '404 Not Found';
    const header = encoder.encode(
      'HTTP/1.1 ' +
        status +
        '\r\nContent-Type: application/octet-stream\r\nContent-Length: ' +
        body.size +
        '\r\nConnection: close\r\n\r\n',
    );
    stream.queue.push(header);
    if (asset && parts[1] === 'GET') {
      stream.body = body;
      stream.offset = 0;
    }
    stream.ended = 2;
  }

  async tick() {
    for (let count = 0; count < 64; count++) {
      const length = this.#api.vm_net_drain_wisp() >>> 0;
      if (!length) break;
      if (length > 65536) throw new RangeError('Invalid guest network frame');
      const packet = new Uint8Array(this.#api.memory.buffer, this.#api.vm_net_wisp_ptr() >>> 0, length).slice();
      this.#guest(packet);
    }
    for (const [id, s] of this.#streams) {
      const room = Math.min(16384, this.#api.vm_net_stream_rx_room(id));
      if (room < 0) {
        this.#retire(id, 2);
        continue;
      }
      if (room && s.queue.length) {
        const head = s.queue[0],
          n = Math.min(room, head.length);
        this.#send(frame(2, id, head.subarray(0, n)));
        if (s.kind === 'relay') s.buffered -= n;
        if (n === head.length) s.queue.shift();
        else s.queue[0] = head.subarray(n);
      } else if (room && s.body && s.offset < s.body.size) {
        const part = new Uint8Array(await s.body.slice(s.offset, s.offset + room).arrayBuffer());
        this.#send(frame(2, id, part));
        s.offset += part.length;
      } else if (s.ended !== undefined && !s.queue.length && (!s.body || s.body.size === s.offset)) {
        this.#send(frame(4, id, [s.ended]));
        this.#streams.delete(id);
      }
    }
  }

  get busy() {
    return this.#streams.size !== 0;
  }
  close() {
    this.#closed = true;
    this.#socket?.close();
    this.#streams.clear();
  }
}
