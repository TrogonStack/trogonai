import type { DescMethod, DescService } from '@bufbuild/protobuf';
import {
  appendHeaders,
  Code,
  ConnectError,
  createHandlerContext,
  createServiceImplSpec,
  type Interceptor,
  type MethodImplSpec,
  type ServiceImpl,
} from '@connectrpc/connect';
import { createAsyncIterable, transformInvokeImplementation, untilFirst } from '@connectrpc/connect/protocol';
import {
  headers as natsHeaders,
  InvalidArgumentError,
  Match,
  type MsgHdrs,
  type NatsConnection,
  type Subscription,
} from '@nats-io/nats-core';
import { type Service, ServiceErrorCodeHeader, ServiceErrorHeader, type ServiceMsg, Svcm } from '@nats-io/services';

import { maxTimerMs, readTimeout } from './deadline.js';
import { Metadata } from './metadata.js';
import { hasStreamControl, openCancelSubject, readControl, streamIdentity } from './protocol.js';
import {
  prepareEncoding,
  prepareEndpoint,
  RouteClaims,
  type RoutingOptions,
  serviceOptions,
  validateSubject,
} from './routing.js';
import { acceptServerStream, type ServerStream } from './session.js';
import { decode, encode, type Encoding, type WireOptions, writeError } from './wire.js';

export interface NatsServiceOptions extends RoutingOptions, WireOptions {
  connection: NatsConnection;
  /** Only handle requests whose reply falls under this inbox namespace. Defaults to _INBOX. */
  inboxPrefix?: string;
  /** Service discovery version when the descriptor omits one. Defaults to 0.0.0. */
  version?: string;
  /** Queue shared by all replicas. Defaults to the NATS Services group q. */
  queue?: string;
  /** Maximum handler lifetime, including requests without a deadline. Defaults to five minutes. */
  maxTimeoutMs?: number;
  /** Maximum unread stream inputs or outputs per call. Defaults to 256. */
  maxPendingMessages?: number;
  /** Maximum concurrent client-streaming and bidirectional calls per registration. Defaults to 256. */
  maxConcurrentStreams?: number;
  interceptors?: Interceptor[];
}

const registrations = new WeakMap<NatsConnection, Map<string, DescMethod>>();

/** Register all methods as native micro endpoints. Stopping a service leaves the connection open. */
export async function registerNatsService<S extends DescService>(
  options: NatsServiceOptions,
  descriptor: S,
  implementation: ServiceImpl<S>,
): Promise<Service> {
  const {
    connection,
    inboxPrefix = '_INBOX',
    maxTimeoutMs = 300_000,
    maxPendingMessages = 256,
    maxConcurrentStreams = 256,
  } = options;
  validateSubject(inboxPrefix, { minTokens: 1, maxTokens: 63, maxBytes: 1000 });
  if (!Number.isInteger(maxTimeoutMs) || maxTimeoutMs < 1 || maxTimeoutMs > maxTimerMs) {
    throw new RangeError('maxTimeoutMs must be a positive 32-bit timer interval');
  }
  if (options.queue === '') throw new TypeError('RPC replicas require a nonempty queue group');
  if (!Number.isSafeInteger(maxPendingMessages) || maxPendingMessages < 1) {
    throw new ConnectError('Invalid pending message limit', Code.InvalidArgument);
  }
  if (!Number.isSafeInteger(maxConcurrentStreams) || maxConcurrentStreams < 1) {
    throw new ConnectError('Invalid concurrent stream limit', Code.InvalidArgument);
  }
  if (connection.isClosed() || connection.isDraining()) {
    throw new ConnectError('NATS connection is unavailable', Code.Unavailable);
  }
  const discovery = serviceOptions(descriptor);
  const { methods } = createServiceImplSpec(descriptor, implementation);
  const active = registrations.get(connection) ?? new Map<string, DescMethod>();
  const routes = new RouteClaims(active);
  const replyPrefix = `${inboxPrefix}.`;
  const endpoints = Object.values(methods).flatMap((spec) => {
    const { subjects, metadata } = prepareEndpoint(spec.method, discovery, options);
    for (const subject of subjects) {
      if (subject.startsWith(replyPrefix)) {
        throw new ConnectError('RPC subjects must be outside the reply namespace', Code.InvalidArgument);
      }
      if (active.has(subject)) throw new ConnectError(`Already serving ${subject}`, Code.AlreadyExists);
    }
    routes.claim(subjects, spec.method);
    return subjects.map((subject, index) => {
      const name = subjects.length === 1 ? spec.method.name : `${spec.method.name}-${index + 1}`;
      return { spec, subject, name, metadata, url: `nats:///${subject}` };
    });
  });

  const shutdown = new AbortController();
  const allowedHeaders = options.allowedHeaders?.slice();
  const config: ResponderConfig = {
    connection,
    maxTimeoutMs,
    shutdownSignal: shutdown.signal,
    registry: options.registry,
    interceptors: options.interceptors ?? [],
    metadata: new Metadata(allowedHeaders),
    allowedHeaders,
    encoding: prepareEncoding(descriptor, discovery),
    maxPendingMessages,
    maxConcurrentStreams,
    activeStreams: new Map(),
  };

  // Reserve before the first await so concurrent registrations cannot race.
  registrations.set(connection, active);
  for (const { subject, spec } of endpoints) active.set(subject, spec.method);
  const cancellations: Subscription[] = [];
  function release() {
    for (const sub of cancellations) sub.unsubscribe();
    for (const { subject } of endpoints) active.delete(subject);
    shutdown.abort(new ConnectError('NATS service stopped', Code.Unavailable));
  }

  let service: Service | undefined;
  try {
    service = await new Svcm(connection).add({
      name: descriptor.name,
      version: discovery.version ?? options.version ?? '0.0.0',
      description: discovery.description,
      metadata: discovery.metadata,
      queue: options.queue,
    });
    void service.stopped.then(release);
    for (const { spec, subject, name, metadata, url } of endpoints) {
      if (spec.kind === 'client_streaming' || spec.kind === 'bidi_streaming') {
        cancellations.push(listenForOpenCancels(config, subject));
      }
      service.addEndpoint(name, {
        subject,
        metadata,
        handler: (_, msg) => {
          // Never let a caller redirect a service reply to another endpoint.
          if (msg.reply?.startsWith(replyPrefix)) {
            return respond(msg, spec, config, url, subject);
          }
        },
      });
    }
    await connection.flush();
    if (service.isStopped) throw (await service.stopped) ?? new ConnectError('Service stopped', Code.Unavailable);
    return service;
  } catch (error) {
    if (service) await service.stop();
    else release();
    throw error;
  }
}

interface ResponderConfig extends WireOptions {
  connection: NatsConnection;
  metadata: Metadata;
  interceptors: Interceptor[];
  encoding: ReturnType<typeof prepareEncoding>;
  maxTimeoutMs: number;
  maxPendingMessages: number;
  maxConcurrentStreams: number;
  activeStreams: Map<string, { token: string; context: Call['context'] }>;
  shutdownSignal: AbortSignal;
}

interface Call {
  msg: ServiceMsg;
  encoding: Encoding;
  context: ReturnType<typeof createHandlerContext>;
  sent: number;
}

// The open is queue-balanced, but its cancellation must reach the winning replica
// even while an interceptor is waiting to authorize the per-call subscription.
function listenForOpenCancels({ connection, activeStreams }: ResponderConfig, methodSubject: string) {
  return connection.subscribe(openCancelSubject(methodSubject), {
    callback(error, msg) {
      if (error) return;
      let identity;
      try {
        if (readControl(msg.headers, msg.data) !== 'cancel') return;
        identity = streamIdentity(methodSubject, msg.headers);
      } catch {
        // Invalid controls on this shared subject cannot be attributed to a call.
        return;
      }
      const active = activeStreams.get(identity.subject);
      if (active?.token === identity.token)
        active.context.abort(new ConnectError('NATS stream canceled', Code.Canceled));
    },
  });
}

async function respond(msg: ServiceMsg, spec: MethodImplSpec, options: ResponderConfig, url: string, subject: string) {
  const streamingInput = spec.kind === 'client_streaming' || spec.kind === 'bidi_streaming';
  let encoding = options.encoding.defaultEncoding;
  let call: Call | undefined;
  try {
    const types = msg.headers?.values('Content-Type', Match.IgnoreCase) ?? [];
    if (types.length > 1) throw new ConnectError('Multiple Content-Type headers', Code.InvalidArgument);
    encoding = options.encoding.select(types[0] ?? 'application/protobuf');
    if (!streamingInput && hasStreamControl(msg.headers)) {
      throw new ConnectError('NATS stream controls require a multi-input method', Code.InvalidArgument);
    }
    if (streamingInput && options.activeStreams.size >= options.maxConcurrentStreams) {
      throw new ConnectError('Too many concurrent request streams', Code.ResourceExhausted);
    }
    const context = createHandlerContext({
      service: spec.method.parent,
      method: spec.method,
      protocolName: 'nats',
      requestMethod: 'PUB',
      url,
      requestHeader: options.metadata.fromNats(msg.headers),
      timeoutMs: readTimeout(msg.headers, options.maxTimeoutMs),
      shutdownSignal: options.shutdownSignal,
    });
    call = { msg, encoding, context, sent: 0 };
    // A handler may ignore cancellation. End its RPC promptly and fence any late replies.
    const { signal } = context;
    signal.throwIfAborted();
    if (streamingInput) {
      const identity = streamIdentity(subject, msg.headers);
      if (options.activeStreams.has(identity.subject)) {
        throw new ConnectError('NATS stream call id is already bound', Code.AlreadyExists);
      }
      options.activeStreams.set(identity.subject, { token: identity.token, context });
      signal.addEventListener('abort', () => options.activeStreams.delete(identity.subject), { once: true });
    }
    const aborted = new Promise<never>((_, reject) => {
      signal.addEventListener('abort', () => reject(signal.reason), { once: true });
    });
    await Promise.race([invoke(call, spec, options, streamingInput ? subject : undefined), aborted]);
  } catch (reason) {
    if (options.connection.isClosed() || options.connection.isDraining()) return;
    const { headers, data } = encodeServiceError(reason, encoding, options);
    if (call) {
      const { responseHeader, responseTrailer } = call.context;
      const metadata = call.sent ? responseTrailer : appendHeaders(responseHeader, responseTrailer);
      for (const [name, values] of options.metadata.toNats(metadata)) {
        for (const value of values) headers.append(name, value);
      }
    }
    sendError(msg, headers, data, encoding);
  } finally {
    call?.context.abort();
  }
}

function encodeServiceError(reason: unknown, encoding: Encoding, options: WireOptions) {
  if (reason instanceof ConnectError) {
    try {
      return writeError(reason, encoding, options);
    } catch {
      // A failure to encode details still needs one terminal reply in the requested encoding.
    }
  }
  return writeError(new ConnectError('Internal service error', Code.Internal), encoding, {});
}

function sendError(msg: ServiceMsg, headers: MsgHdrs, data: Uint8Array, encoding: Encoding) {
  const code = Number(headers.get(ServiceErrorCodeHeader));
  try {
    msg.respondError(code, headers.get(ServiceErrorHeader), data, { headers });
    return;
  } catch (cause) {
    // Only a local payload rejection is safe to retry.
    if (!(cause instanceof InvalidArgumentError)) return;
  }
  try {
    const minimal = writeError(new ConnectError('', code), encoding, {});
    msg.respondError(code, '', minimal.data, { headers: minimal.headers });
  } catch {
    // If even the code and required headers cannot be sent, the caller's deadline ends the call.
  }
}

function send(msg: ServiceMsg, headers: MsgHdrs, data?: Uint8Array) {
  try {
    msg.respond(data, { headers });
  } catch (cause) {
    if (!(cause instanceof InvalidArgumentError)) throw cause;
    throw new ConnectError('Response exceeds NATS payload limit', Code.ResourceExhausted);
  }
}

async function* decodeInputs(
  inputs: AsyncIterable<Uint8Array>,
  spec: MethodImplSpec,
  encoding: Encoding,
  registry: WireOptions['registry'],
) {
  for await (const data of inputs) {
    try {
      yield decode(spec.method.input, data, encoding, registry);
    } catch {
      throw new ConnectError('Malformed request message', Code.InvalidArgument);
    }
  }
}

async function invoke(call: Call, spec: MethodImplSpec, options: ResponderConfig, streamSubject?: string) {
  const { msg, context, encoding } = call;
  let stream: ServerStream | undefined;
  let responses;
  if (streamSubject !== undefined) {
    // Header-only interceptors can reject before we bind a subject. Reading
    // input, invoking the handler and replying directly all need the same ack.
    let opening: Promise<ServerStream> | undefined;
    const open = () => {
      context.signal.throwIfAborted();
      return (opening ??= acceptServerStream(options, msg, streamSubject, encoding, context));
    };
    async function* inputs() {
      yield* (await open()).inputs();
    }
    const beforeHandler: Interceptor = (next) => async (req) => {
      await open();
      context.signal.throwIfAborted();
      return next(req);
    };
    const run = transformInvokeImplementation(spec, context, [...options.interceptors, beforeHandler]);
    responses = await untilFirst(run(decodeInputs(inputs(), spec, encoding, options.registry)));
    try {
      stream = await open();
    } catch (error) {
      // A short-circuiting interceptor may have yielded a reply after cancellation.
      // The response loop won't get a chance to close its iterator.
      void responses[Symbol.asyncIterator]()
        .return?.()
        .catch(() => {});
      throw error;
    }
  } else {
    const run = transformInvokeImplementation(spec, context, options.interceptors);
    responses = run(decodeInputs(createAsyncIterable([msg.data]), spec, encoding, options.registry));
  }
  if (spec.kind === 'client_streaming') {
    let response;
    for await (const item of responses) {
      if (response !== undefined) throw new ConnectError('Client stream requires exactly one response', Code.Internal);
      response = item;
    }
    if (response === undefined) throw new ConnectError('Client stream requires exactly one response', Code.Internal);
    context.signal.throwIfAborted();
    const headers = options.metadata.toNats(context.responseHeader);
    headers.set('Content-Type', encoding);
    options.metadata.appendTrailers(headers, context.responseTrailer);
    send(msg, headers, encode(spec.method.output, response, encoding, options.registry));
    return;
  }
  let itemHeaders: MsgHdrs | undefined;
  for await (const response of responses) {
    if (stream) await stream.takeCredit();
    context.signal.throwIfAborted();
    const data = encode(spec.method.output, response, encoding, options.registry);
    if (call.sent === 0) {
      const headers = options.metadata.toNats(context.responseHeader);
      headers.set('Content-Type', encoding);
      if (spec.kind === 'unary') options.metadata.appendTrailers(headers, context.responseTrailer);
      send(msg, headers, data);
    } else {
      if (!itemHeaders) {
        itemHeaders = natsHeaders();
        itemHeaders.set('Content-Type', encoding);
      }
      send(msg, itemHeaders, data);
    }
    // Let I/O and deadlines run even for an immediately ready, unbounded generator.
    if (++call.sent % 64 === 0) await options.connection.flush();
  }
  if (spec.kind === 'server_streaming' || spec.kind === 'bidi_streaming') {
    context.signal.throwIfAborted();
    const headers = options.metadata.toNats(call.sent === 0 ? context.responseHeader : context.responseTrailer);
    if (call.sent === 0) options.metadata.appendTrailers(headers, context.responseTrailer);
    headers.set('grpc-status', '0');
    send(msg, headers);
  }
}
