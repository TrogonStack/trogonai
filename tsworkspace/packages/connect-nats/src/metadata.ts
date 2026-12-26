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

export function readTrailers(source: MsgHdrs | undefined, options: { allowedHeaders?: readonly string[] }): Headers {
  const trailers = headers();
  for (const [key, values] of source ?? []) {
    if (key.toLowerCase().startsWith('trailer-') && key.length > 8) {
      for (const value of values) trailers.append(key.slice(8), value);
    }
  }
  return new Metadata(options.allowedHeaders).fromNats(trailers);
}
