import { StatusSchema } from '@buf/googleapis_googleapis.bufbuild_es/google/rpc/status_pb.js';
import {
  create,
  createRegistry,
  type DescMessage,
  fromBinary,
  fromJsonString,
  type MessageShape,
  type Registry,
  toBinary,
  toJsonString,
} from '@bufbuild/protobuf';
import { anyPack, AnySchema } from '@bufbuild/protobuf/wkt';
import { Code, ConnectError } from '@connectrpc/connect';
import { headers, Match, type MsgHdrs } from '@nats-io/nats-core';

export type Encoding = 'application/protobuf' | 'application/json';

export interface WireOptions {
  /** Message descriptors for google.protobuf.Any in protobuf JSON, including error details. */
  registry?: Registry;
  /** Application metadata allowed in both directions. Defaults to none. */
  allowedHeaders?: readonly string[];
}

const utf8 = new TextEncoder();
const strictUtf8 = new TextDecoder('utf-8', { fatal: true });

export function encode<D extends DescMessage>(
  schema: D,
  message: MessageShape<D>,
  encoding: Encoding,
  registry?: Registry,
): Uint8Array {
  return encoding === 'application/protobuf'
    ? toBinary(schema, message)
    : utf8.encode(toJsonString(schema, message, { registry }));
}

export function decode<D extends DescMessage>(
  schema: D,
  bytes: Uint8Array,
  encoding: Encoding,
  registry?: Registry,
): MessageShape<D> {
  return encoding === 'application/protobuf'
    ? fromBinary(schema, bytes)
    : fromJsonString(schema, strictUtf8.decode(bytes), { registry });
}

const protocolHeader = /^(?:nats|grpc|connect|content|trailer|proxy|sec|access-control|x-forwarded)-/;
const httpHeader =
  /^(?:host|connection|keep-alive|te|trailer|transfer-encoding|upgrade|location|forwarded|date|accept-encoding)$/;
const sensitive =
  /(?:^|[-_.])(?:authorization|auth|cookie|token|api[-_.]?key|principal|identity|user|reply|subject)(?:[-_.]|$)/;

function permitted(name: string, options: WireOptions): boolean {
  return (
    /^[a-z0-9_.-]+$/.test(name) &&
    !protocolHeader.test(name) &&
    !httpHeader.test(name) &&
    !sensitive.test(name) &&
    options.allowedHeaders?.some((key) => key.toLowerCase() === name) === true
  );
}

export function filterHeaders(source: Headers, options: WireOptions): Headers {
  const target = new Headers();
  source.forEach((value, name) => {
    if (permitted(name, options) && /^[ -~]*$/.test(value)) target.set(name, value);
  });
  return target;
}

export function toNatsHeaders(source: Headers, options: WireOptions): MsgHdrs {
  const target = headers();
  filterHeaders(source, options).forEach((value, name) => target.set(name, value));
  return target;
}

export function fromNatsHeaders(source: MsgHdrs | undefined, options: WireOptions): Headers {
  const target = new Headers();
  for (const [name, values] of source ?? []) {
    if (!permitted(name.toLowerCase(), options)) continue;
    for (const value of values) {
      if (/^[ -~]*$/.test(value)) target.append(name, value);
    }
  }
  return target;
}

const errorCode = 'Nats-Service-Error-Code';
const errorMessage = 'Nats-Service-Error';

export function readError(
  source: MsgHdrs | undefined,
  data: Uint8Array,
  fallbackEncoding: Encoding,
  options: WireOptions,
): ConnectError | undefined {
  if (!source) return;
  const codes = source.values(errorCode, Match.IgnoreCase);
  if (!codes.length) return;
  const metadata = fromNatsHeaders(source, options);
  if (codes.length !== 1 || !/^(?:[1-9]|1[0-6])$/.test(codes[0])) {
    return new ConnectError('Invalid NATS service error code', Code.DataLoss, metadata);
  }

  const types = source.values('Content-Type', Match.IgnoreCase);
  const encoding = types[0]?.toLowerCase() ?? fallbackEncoding;
  if (types.length > 1 || (encoding !== 'application/protobuf' && encoding !== 'application/json')) {
    return new ConnectError('Invalid NATS service error content type', Code.DataLoss, metadata);
  }

  const code = Number(codes[0]);
  const [message] = source.values(errorMessage, Match.IgnoreCase);
  try {
    const status = decode(StatusSchema, data, encoding, options.registry);
    const conflict = message !== undefined && !isMessageMirror(message, status.message);
    const error = new ConnectError(conflict ? message : status.message, code, metadata);
    error.details = status.details.map(({ typeUrl, value }) => ({
      type: typeUrl.slice(typeUrl.lastIndexOf('/') + 1),
      value,
    }));
    return error;
  } catch (cause) {
    // A corrupt Status or an unknown JSON Any cannot undo a service error.
    return new ConnectError(message ?? 'NATS service error', code, metadata, undefined, cause);
  }
}

function headerMessage(message: string): string {
  return message.replace(/[\r\n]+/g, ' ').trim();
}

function isMessageMirror(header: string, message: string): boolean {
  if (header === message) return true;
  const value = header.trim();
  // Producers replace either each line-break character or a whole run with one space.
  return value === headerMessage(message) || value === message.replace(/[\r\n]/g, ' ').trim();
}

export function writeError(
  error: ConnectError,
  encoding: Encoding,
  options: WireOptions,
): { headers: MsgHdrs; data: Uint8Array } {
  const target = toNatsHeaders(error.metadata, options);
  const code = Number.isInteger(error.code) && error.code >= 1 && error.code <= 16 ? error.code : Code.Unknown;
  target.set('Content-Type', encoding);
  target.set(errorCode, String(code));
  target.set(errorMessage, headerMessage(error.rawMessage));

  const status = create(StatusSchema, { code, message: error.rawMessage });
  try {
    status.details = error.details.map((detail) =>
      'desc' in detail
        ? anyPack(detail.desc, create(detail.desc, detail.value))
        : create(AnySchema, { typeUrl: `type.googleapis.com/${detail.type}`, value: detail.value }),
    );
    const registry =
      encoding === 'application/json' && status.details.length
        ? createRegistry(
            ...(options.registry ? [options.registry] : []),
            ...error.details.flatMap((detail) => ('desc' in detail ? [detail.desc] : [])),
          )
        : options.registry;
    return { headers: target, data: encode(StatusSchema, status, encoding, registry) };
  } catch (cause) {
    throw new ConnectError('Failed to encode NATS service error', Code.Internal, undefined, undefined, cause);
  }
}
