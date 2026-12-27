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
import { anyPack } from '@bufbuild/protobuf/wkt';
import { Code, ConnectError } from '@connectrpc/connect';
import { Match, type Msg, type MsgHdrs } from '@nats-io/nats-core';

import { Metadata } from './metadata.js';

export type Encoding = 'application/protobuf' | 'application/json';

export interface WireOptions {
  /** Message descriptors for google.protobuf.Any in protobuf JSON, including error details. */
  registry?: Registry;
  /** Exact, case-insensitive names to forward in both directions, including credentials if listed. Defaults to none. */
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

export function filterHeaders(source: Headers, options: WireOptions): Headers {
  return new Metadata(options.allowedHeaders).filter(source);
}

export function toNatsHeaders(source: Headers, options: WireOptions): MsgHdrs {
  return new Metadata(options.allowedHeaders).toNats(source);
}

export function fromNatsHeaders(source: MsgHdrs | undefined, options: WireOptions): Headers {
  return new Metadata(options.allowedHeaders).fromNats(source);
}

const errorCode = 'Nats-Service-Error-Code';
const errorMessage = 'Nats-Service-Error';
const errorCodeKey = errorCode.toLowerCase();

// Preserve duplicates as invalid values, including differently cased names.
function singleValue(previous: string | undefined, values: string[]): string {
  return previous === undefined && values.length === 1 ? values[0] : '';
}

/** The inbox and decoder share one pass over the reply's protocol headers. */
export function inspectReply({ headers, data }: Msg) {
  let status: string | undefined;
  let contentType: string | undefined;
  let failed = headers?.hasError ?? false;
  if (headers) {
    for (const [key, values] of headers) {
      switch (key.toLowerCase()) {
        case errorCodeKey:
          failed = true;
          break;
        case 'grpc-status':
          status = singleValue(status, values);
          break;
        case 'content-type':
          contentType = singleValue(contentType, values);
          break;
      }
    }
  }
  return { headers, data, failed, status, contentType: contentType?.toLowerCase() ?? 'application/protobuf' };
}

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

  try {
    const status = create(StatusSchema, {
      code,
      message: error.rawMessage,
      // Incoming Connect details already contain the serialized bytes and may lack a descriptor.
      details: error.details.map((detail) =>
        'desc' in detail
          ? anyPack(detail.desc, create(detail.desc, detail.value))
          : { typeUrl: `type.googleapis.com/${detail.type}`, value: detail.value },
      ),
    });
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
