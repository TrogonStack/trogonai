import { headers, type MsgHdrs } from '@nats-io/nats-core';

const validName = /^[a-z0-9_.-]+$/;
const printable = /^[ -~]*$/;

function isTransportHeader(name: string): boolean {
  return (
    name === 'content-type' ||
    name === 'grpc-timeout' ||
    name === 'grpc-status' ||
    name.startsWith('nats-') ||
    name.startsWith('trailer-')
  );
}

export class Metadata {
  private readonly allowed = new Set<string>();

  constructor(allowedHeaders: readonly string[] = []) {
    for (const key of allowedHeaders) {
      const name = key.toLowerCase();
      if (validName.test(name) && !isTransportHeader(name)) this.allowed.add(name);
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

  appendTrailers(target: MsgHdrs, source: Headers): void {
    this.copy(source, target, 'Trailer-');
  }

  private copy(source: Headers, target: Headers | MsgHdrs, prefix = ''): void {
    if (!this.allowed.size) return;
    source.forEach((value, name) => {
      if (this.allowed.has(name) && printable.test(value)) target.set(prefix + name, value);
    });
  }

  fromNats(source: MsgHdrs | undefined, target = new Headers(), trailers?: Headers): Headers {
    if (!source || !this.allowed.size) return target;
    for (const [key, values] of source) {
      let name = key.toLowerCase();
      let destination = target;
      // Unary and empty stream replies carry trailers beside initial metadata.
      if (name.startsWith('trailer-')) {
        if (!trailers) continue;
        name = name.slice(8);
        destination = trailers;
      }
      if (!this.allowed.has(name)) continue;
      for (const value of values) {
        if (printable.test(value)) destination.append(name, value);
      }
    }
    return target;
  }
}
