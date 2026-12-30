import type { DescMessage, DescMethod, MessageShape } from '@bufbuild/protobuf';
import { Code, ConnectError, createContextValues, type Interceptor, type Transport } from '@connectrpc/connect';
import { runStreamingCall, runUnaryCall, untilFirst } from '@connectrpc/connect/protocol';

import { maxTimerMs, remainingTimeout } from './deadline.js';
import { type InboxOptions, monitorConnection, replies } from './inbox.js';
import { Metadata } from './metadata.js';
import {
  type ClientRoutingOptions,
  createMethodResolver,
  type PreparedMethod,
  RouteClaims,
  validateSubject,
} from './routing.js';
import { streamRequests } from './session.js';
import { decode, encode, type Encoding, readError, type WireOptions } from './wire.js';

export interface NatsTransportOptions extends InboxOptions, ClientRoutingOptions, WireOptions {
  /** Default deadline in milliseconds. Per-call timeouts take precedence. Defaults to 30 seconds. */
  timeoutMs?: number;
  /** Defaults to binary protobuf unless the service requires JSON. */
  encoding?: Encoding;
  interceptors?: Interceptor[];
}

function validateTimeout(ms: number) {
  if (!Number.isFinite(ms) || ms > maxTimerMs) throw new ConnectError('Invalid RPC timeout', Code.InvalidArgument);
  if (ms <= 0) throw new ConnectError('RPC deadline exceeded', Code.DeadlineExceeded);
  return ms;
}

// Connect asks for an iterator again during cleanup. Share the pump's iterator
// without acquiring an input source for a call that never starts reading.
function requestMessages<T>(input: AsyncIterable<T>): AsyncIterableIterator<T> {
  const end = { done: true, value: undefined } as const;
  const stream = typeof ReadableStream !== 'undefined' && input instanceof ReadableStream ? input : undefined;
  let iterator: AsyncIterator<T> | undefined;
  let reader: ReadableStreamDefaultReader<T> | undefined;
  let closed = false;

  async function close(reason?: unknown) {
    if (closed) return end;
    closed = true;
    if (reader) {
      // A Web Stream iterator queues return() behind a pending read. Cancel
      // the reader directly and release its lock even if the producer stalls.
      const canceled = reader.cancel(reason);
      reader.releaseLock();
      await canceled;
    } else {
      await iterator?.return?.();
    }
    return end;
  }

  return {
    [Symbol.asyncIterator]() {
      return this;
    },
    async next() {
      if (closed) return end;
      if (stream) {
        reader ??= stream.getReader();
        const result = await reader.read();
        if (!result.done) return result;
        if (!closed) reader.releaseLock();
        closed = true;
        return end;
      }
      iterator ??= input[Symbol.asyncIterator]();
      const result = await iterator.next();
      if (result.done) closed = true;
      return result;
    },
    async throw(reason) {
      if (closed) return end;
      if (reader) return close(reason);
      return iterator?.throw?.(reason) ?? end;
    },
    return: () => close(),
  };
}

async function singleRequest<T>(input: AsyncIterable<T>, signal: AbortSignal): Promise<T> {
  signal.throwIfAborted();
  const iterator = requestMessages(input);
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
    void iterator.return?.().catch(() => {});
  }
}

interface TransportConfig extends InboxOptions, WireOptions {
  readonly metadata: Metadata;
}

async function* exchange<I extends DescMessage, O extends DescMessage>(
  options: TransportConfig,
  {
    method: rpc,
    signal,
    header: requestHeader,
  }: { method: DescMethod & { input: I; output: O }; signal: AbortSignal; header: Headers },
  request: { single: MessageShape<I> } | { inputs: AsyncIterable<MessageShape<I>> },
  { subject, encoding }: PreparedMethod,
  deadline: number,
  { header, trailer }: { header: Headers; trailer: Headers },
): AsyncGenerator<MessageShape<O>> {
  const stream = rpc.methodKind === 'server_streaming' || rpc.methodKind === 'bidi_streaming';
  const outgoing = options.metadata.toNats(requestHeader);
  outgoing.set('Content-Type', encoding);
  const payload =
    'single' in request ? encode(rpc.input, request.single, encoding, options.registry) : new Uint8Array();
  const requests =
    'inputs' in request
      ? streamRequests(
          options,
          subject,
          encodedInputs(rpc.input, request.inputs, encoding, options.registry, signal),
          encoding,
          outgoing,
        )
      : undefined;
  outgoing.set('grpc-timeout', remainingTimeout(deadline));
  let first = true;
  for await (const reply of replies(options, subject, payload, outgoing, signal, stream, requests)) {
    const { headers, data, status, failed, contentType } = reply;
    if (failed) {
      const fault = readError(headers, data, encoding, options);
      if (fault) throw fault;
      throw new ConnectError(headers?.code === 503 ? 'No NATS responders' : 'NATS request failed', Code.Unavailable);
    }
    const terminal = status !== undefined;
    if (first) options.metadata.fromNats(headers, header, !stream || terminal ? trailer : undefined);
    if (terminal) {
      if (!stream || status !== '0' || data.length !== 0) {
        throw new ConnectError('Invalid NATS stream terminator', Code.DataLoss);
      }
      if (!first) options.metadata.fromNats(headers, trailer);
      return;
    }
    if (contentType !== encoding) {
      throw new ConnectError('Unexpected NATS response content type', Code.DataLoss);
    }
    let item;
    try {
      item = decode(rpc.output, data, encoding, options.registry);
    } catch (cause) {
      throw new ConnectError('Malformed NATS response', Code.DataLoss, undefined, undefined, cause);
    }
    yield item;
    if (!stream) return;
    first = false;
  }
  throw new ConnectError('Incomplete NATS response', Code.Unavailable);
}

function encodedInputs<I extends DescMessage>(
  schema: I,
  input: AsyncIterable<MessageShape<I>>,
  encoding: Encoding,
  registry: WireOptions['registry'],
  signal: AbortSignal,
): AsyncIterableIterator<Uint8Array> {
  // An interceptor may replace the original input. Forward return directly
  // to the active source, even when next is still waiting for data.
  const messages = requestMessages(input);
  return {
    [Symbol.asyncIterator]() {
      return this;
    },
    async next() {
      const item = await messages.next();
      if (item.done) return { done: true, value: undefined };
      signal.throwIfAborted();
      return { done: false, value: encode(schema, item.value, encoding, registry) };
    },
    async return() {
      await messages.return?.();
      return { done: true, value: undefined };
    },
  };
}

/** Use with Connect's createClient. The caller owns the connection and its credentials. */
export function createNatsTransport(options: NatsTransportOptions): Transport {
  return prepareTransport(options).transport;
}

export function prepareTransport(options: NatsTransportOptions, methods: readonly DescMethod[] = []) {
  const { interceptors, timeoutMs = 30_000, maxPendingMessages = 256, ...settings } = options;
  validateTimeout(timeoutMs);
  if (!Number.isSafeInteger(maxPendingMessages) || maxPendingMessages < 1) {
    throw new ConnectError('Invalid pending message limit', Code.InvalidArgument);
  }
  if (settings.inboxPrefix !== undefined)
    validateSubject(settings.inboxPrefix, { minTokens: 1, maxTokens: 63, maxBytes: 1000 });
  const allowedHeaders = settings.allowedHeaders?.slice();
  const config = {
    ...settings,
    maxPendingMessages,
    subjectLimits: { ...settings.subjectLimits },
    allowedHeaders,
    metadata: new Metadata(allowedHeaders),
  };
  const routes = new RouteClaims();
  const route = createMethodResolver(config, config.encoding, routes);
  for (const method of methods) route(method);
  monitorConnection(config.connection);

  const transport: Transport = {
    async unary(method, signal, timeout, headers, input, contextValues = createContextValues()) {
      if (method.methodKind !== 'unary') throw new ConnectError('Expected a unary RPC', Code.Unimplemented);
      const prepared = route(method);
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
          url: prepared.url,
          requestMethod: 'PUB',
          header: new Headers(headers),
          message: input,
          contextValues,
        },
        next: async (req) => {
          const response = { method, service: method.parent, header: new Headers(), trailer: new Headers() };
          for await (const message of exchange(config, req, { single: req.message }, prepared, deadline, response)) {
            return { ...response, stream: false, message };
          }
          throw new ConnectError('Missing unary reply', Code.DataLoss);
        },
      });
    },

    async stream(method, signal, timeout, headers, input, contextValues = createContextValues()) {
      if (
        method.methodKind !== 'server_streaming' &&
        method.methodKind !== 'client_streaming' &&
        method.methodKind !== 'bidi_streaming'
      ) {
        throw new ConnectError('Expected a streaming RPC', Code.Unimplemented);
      }
      const prepared = route(method);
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
          url: prepared.url,
          requestMethod: 'PUB',
          header: new Headers(headers),
          message: requestMessages(input),
          contextValues,
        },
        next: async (req) => {
          const response = { method, service: method.parent, header: new Headers(), trailer: new Headers() };
          const request =
            method.methodKind === 'server_streaming'
              ? { single: await singleRequest(req.message, req.signal) }
              : { inputs: req.message };
          const message = await untilFirst(exchange(config, req, request, prepared, deadline, response));
          return { ...response, stream: true, message };
        },
      });
    },
  };
  return { transport, routes, metadata: config.metadata };
}
