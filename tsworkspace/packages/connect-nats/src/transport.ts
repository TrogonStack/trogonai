import type { DescMessage, DescMethod, MessageShape } from '@bufbuild/protobuf';
import { Code, ConnectError, createContextValues, type Interceptor, type Transport } from '@connectrpc/connect';
import { runStreamingCall, runUnaryCall, untilFirst } from '@connectrpc/connect/protocol';
import { Match } from '@nats-io/nats-core';

import { remainingTimeout } from './deadline.js';
import { type InboxOptions, monitorConnection, replies } from './inbox.js';
import { readTrailers } from './metadata.js';
import { resolveSubject, type RoutingOptions, selectEncoding, validateSubject } from './routing.js';
import { decode, encode, type Encoding, fromNatsHeaders, readError, toNatsHeaders, type WireOptions } from './wire.js';

export interface NatsTransportOptions extends InboxOptions, RoutingOptions, WireOptions {
  /** Default deadline in milliseconds. Per-call timeouts take precedence. Defaults to 30 seconds. */
  timeoutMs?: number;
  /** Defaults to binary protobuf unless the service requires JSON. */
  encoding?: Encoding;
  interceptors?: Interceptor[];
}

function validateTimeout(ms: number) {
  if (!Number.isFinite(ms) || ms > 0x7fffffff) throw new ConnectError('Invalid RPC timeout', Code.InvalidArgument);
  if (ms <= 0) throw new ConnectError('RPC deadline exceeded', Code.DeadlineExceeded);
  return ms;
}

async function singleRequest<T>(input: AsyncIterable<T>, signal: AbortSignal): Promise<T> {
  signal.throwIfAborted();
  const iterator = input[Symbol.asyncIterator]();
  let abort: () => void;
  const canceled = new Promise<never>((_, reject) => {
    abort = () => reject(signal.reason);
    signal.addEventListener('abort', abort, { once: true });
  });
  try {
    const first = await Promise.race([iterator.next(), canceled]);
    if (first.done || !(await Promise.race([iterator.next(), canceled])).done) {
      throw new ConnectError('A server stream requires exactly one request', Code.InvalidArgument);
    }
    return first.value;
  } finally {
    signal.removeEventListener('abort', abort!);
  }
}

function metadata(target: Headers, source: Headers) {
  source.forEach((value, name) => target.set(name, value));
}

async function* exchange<I extends DescMessage, O extends DescMessage>(
  options: NatsTransportOptions,
  {
    method: rpc,
    signal,
    header: requestHeader,
  }: { method: DescMethod & { input: I; output: O }; signal: AbortSignal; header: Headers },
  request: MessageShape<I>,
  subject: string,
  deadline: number,
  { header, trailer }: { header: Headers; trailer: Headers },
): AsyncGenerator<MessageShape<O>> {
  const stream = rpc.methodKind === 'server_streaming';
  const encoding = selectEncoding(rpc.parent, options.encoding);
  const headers = toNatsHeaders(requestHeader, options);
  headers.set('Content-Type', encoding);
  const data = encode(rpc.input, request, encoding, options.registry);
  headers.set('grpc-timeout', remainingTimeout(deadline));
  let first = true;
  for await (const msg of replies(options, subject, data, headers, signal, stream)) {
    const types = msg.headers?.values('Content-Type', Match.IgnoreCase) ?? [];
    const type = types[0] ?? 'application/protobuf';
    const fault = readError(
      msg.headers,
      msg.data,
      type === 'application/json' ? type : 'application/protobuf',
      options,
    );
    if (fault) throw fault;
    if (msg.headers?.hasError) {
      throw new ConnectError(msg.headers.code === 503 ? 'No NATS responders' : 'NATS request failed', Code.Unavailable);
    }
    const status = msg.headers?.values('grpc-status', Match.IgnoreCase) ?? [];
    if (first) {
      metadata(header, fromNatsHeaders(msg.headers, options));
      if (!stream || status.length) metadata(trailer, readTrailers(msg.headers, options));
    }
    if (status.length) {
      if (!stream || status.length !== 1 || status[0] !== '0' || msg.data.length !== 0) {
        throw new ConnectError('Invalid NATS stream terminator', Code.DataLoss);
      }
      if (!first) metadata(trailer, fromNatsHeaders(msg.headers, options));
      return;
    }
    if (types.length > 1 || type !== encoding) {
      throw new ConnectError('Unexpected NATS response content type', Code.DataLoss);
    }
    let item;
    try {
      item = decode(rpc.output, msg.data, encoding, options.registry);
    } catch (cause) {
      throw new ConnectError('Malformed NATS response', Code.DataLoss, undefined, undefined, cause);
    }
    yield item;
    if (!stream) return;
    first = false;
  }
  throw new ConnectError('Incomplete NATS response', Code.Unavailable);
}

/** Use with Connect's createClient. The caller owns the connection and its credentials. */
export function createNatsTransport(options: NatsTransportOptions): Transport {
  const { interceptors, timeoutMs = 30_000, maxPendingMessages = 256 } = options;
  validateTimeout(timeoutMs);
  if (!Number.isSafeInteger(maxPendingMessages) || maxPendingMessages < 1) {
    throw new ConnectError('Invalid pending message limit', Code.InvalidArgument);
  }
  if (options.inboxPrefix !== undefined)
    validateSubject(options.inboxPrefix, { minTokens: 1, maxTokens: 63, maxBytes: 1000 });
  monitorConnection(options.connection);
  const routes = new Map<string, DescMethod>();
  function route(method: DescMethod) {
    const subject = resolveSubject(method, options);
    const previous = routes.get(subject);
    if (previous && previous !== method)
      throw new ConnectError(`NATS subject collision on ${subject}`, Code.InvalidArgument);
    routes.set(subject, method);
    return subject;
  }

  return {
    async unary(method, signal, timeout, headers, input, contextValues = createContextValues()) {
      if (method.methodKind !== 'unary') throw new ConnectError('Expected a unary RPC', Code.Unimplemented);
      const subject = route(method);
      const ms = validateTimeout(timeout ?? timeoutMs);
      const deadline = performance.now() + ms;
      return runUnaryCall({
        interceptors,
        signal,
        timeoutMs: ms,
        req: {
          stream: false,
          method,
          service: method.parent,
          url: `nats:///${subject}`,
          requestMethod: 'PUB',
          header: new Headers(headers),
          message: input,
          contextValues,
        },
        next: async (req) => {
          const response = { method, service: method.parent, header: new Headers(), trailer: new Headers() };
          for await (const message of exchange(options, req, req.message, subject, deadline, response)) {
            return { ...response, stream: false, message };
          }
          throw new ConnectError('Missing unary reply', Code.DataLoss);
        },
      });
    },

    async stream(method, signal, timeout, headers, input, contextValues = createContextValues()) {
      if (method.methodKind !== 'server_streaming') {
        throw new ConnectError('NATS requires a single request message', Code.Unimplemented);
      }
      const subject = route(method);
      const ms = validateTimeout(timeout ?? timeoutMs);
      const deadline = performance.now() + ms;
      return runStreamingCall({
        interceptors,
        signal,
        timeoutMs: ms,
        req: {
          stream: true,
          method,
          service: method.parent,
          url: `nats:///${subject}`,
          requestMethod: 'PUB',
          header: new Headers(headers),
          message: input,
          contextValues,
        },
        next: async (req) => {
          const request = await singleRequest(req.message, req.signal);
          const response = { method, service: method.parent, header: new Headers(), trailer: new Headers() };
          const message = await untilFirst(exchange(options, req, request, subject, deadline, response));
          return { ...response, stream: true, message };
        },
      });
    },
  };
}
