import { headers, type MsgHdrs } from '@nats-io/nats-core';

const reservedPrefixes = [
  'nats-',
  'grpc-',
  'connect-',
  'content-',
  'trailer-',
  'proxy-',
  'sec-',
  'access-control-',
  'x-forwarded-',
];
const reservedHeaders = new Set([
  'host',
  'connection',
  'keep-alive',
  'te',
  'trailer',
  'transfer-encoding',
  'upgrade',
  'location',
  'forwarded',
  'date',
  'accept-encoding',
]);
const sensitiveParts = new Set([
  'authorization',
  'auth',
  'cookie',
  'token',
  'apikey',
  'principal',
  'identity',
  'user',
  'reply',
  'subject',
]);
const printable = /^[ -~]*$/;

function isApplicationHeader(name: string): boolean {
  if (!/^[a-z0-9_.-]+$/.test(name) || reservedHeaders.has(name)) return false;
  if (reservedPrefixes.some((prefix) => name.startsWith(prefix))) return false;

  const parts = name.replaceAll('_', '-').replaceAll('.', '-').split('-');
  return !parts.some((part, i) => sensitiveParts.has(part) || (part === 'api' && parts[i + 1] === 'key'));
}

export class Metadata {
  private readonly allowed = new Set<string>();

  constructor(allowedHeaders: readonly string[] = []) {
    for (const key of allowedHeaders) {
      const name = key.toLowerCase();
      if (isApplicationHeader(name)) this.allowed.add(name);
    }
  }

  filter(source: Headers): Headers {
    const target = new Headers();
    this.copy(source, target);
    return target;
  }

  toNats(source: Headers): MsgHdrs {
    const target = headers();
    this.copy(source, target);
    return target;
  }

  private copy(source: Headers, target: Headers | MsgHdrs): void {
    if (!this.allowed.size) return;
    source.forEach((value, name) => {
      if (this.allowed.has(name) && printable.test(value)) target.set(name, value);
    });
  }

  fromNats(source: MsgHdrs | undefined): Headers {
    const target = new Headers();
    if (!source || !this.allowed.size) return target;
    for (const [name, values] of source) {
      if (!this.allowed.has(name.toLowerCase())) continue;
      for (const value of values) {
        if (printable.test(value)) target.append(name, value);
      }
    }
    return target;
  }
}
