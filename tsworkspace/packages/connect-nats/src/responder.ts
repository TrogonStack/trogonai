import type { DescService } from '@bufbuild/protobuf';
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
import { createAsyncIterable, transformInvokeImplementation } from '@connectrpc/connect/protocol';
import {
  headers as natsHeaders,
  InvalidArgumentError,
  Match,
  type MsgHdrs,
  type NatsConnection,
} from '@nats-io/nats-core';
import { type Service, ServiceErrorCodeHeader, ServiceErrorHeader, type ServiceMsg, Svcm } from '@nats-io/services';

import { readTimeout } from './deadline.js';
import { appendTrailers } from './metadata.js';
import {
  methodOptions,
  resolveSubject,
  type RoutingOptions,
  selectEncoding,
  serviceOptions,
  validateRoutes,
  validateSubject,
} from './routing.js';
import { decode, encode, type Encoding, fromNatsHeaders, toNatsHeaders, type WireOptions, writeError } from './wire.js';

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
  interceptors?: Interceptor[];
}

const registrations = new WeakMap<NatsConnection, Set<string>>();

/** Register all methods as native micro endpoints. Stopping a service leaves the connection open. */
export async function registerNatsService<S extends DescService>(
  options: NatsServiceOptions,
  descriptor: S,
  implementation: ServiceImpl<S>,
): Promise<Service> {
  const { connection, inboxPrefix = '_INBOX', maxTimeoutMs = 300_000 } = options;
  validateSubject(inboxPrefix, { minTokens: 1, maxTokens: 63, maxBytes: 1000 });
  if (!Number.isInteger(maxTimeoutMs) || maxTimeoutMs < 1 || maxTimeoutMs > 0x7fffffff) {
    throw new RangeError('maxTimeoutMs must be a positive 32-bit timer interval');
  }
  if (options.queue === '') throw new TypeError('RPC replicas require a nonempty queue group');
  if (connection.isClosed() || connection.isDraining()) {
    throw new ConnectError('NATS connection is unavailable', Code.Unavailable);
  }
  validateRoutes([descriptor], options);
  const discovery = serviceOptions(descriptor);
  const defaultEncoding = selectEncoding(descriptor);
  const { methods } = createServiceImplSpec(descriptor, implementation);
  const active = registrations.get(connection) ?? new Set<string>();
  const endpoints = Object.values(methods).map((spec) => {
    if (spec.kind !== 'unary' && spec.kind !== 'server_streaming') {
      throw new ConnectError('NATS requires a single request message', Code.Unimplemented);
    }
    const subject = resolveSubject(spec.method, options);
    if (subject.startsWith(`${inboxPrefix}.`)) {
      throw new ConnectError('RPC subjects must be outside the reply namespace', Code.InvalidArgument);
    }
    if (active.has(subject)) throw new ConnectError(`Already serving ${subject}`, Code.AlreadyExists);
    return { spec, subject, metadata: methodOptions(spec.method).metadata };
  });

  // Reserve before the first await so concurrent registrations cannot race.
  registrations.set(connection, active);
  for (const { subject } of endpoints) active.add(subject);
  const shutdown = new AbortController();
  function release() {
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
    for (const { spec, subject, metadata } of endpoints) {
      service.addEndpoint(spec.method.name, {
        subject,
        metadata,
        handler: (_, msg) => {
          // Never let a caller redirect a service reply to another endpoint.
          if (msg.reply?.startsWith(`${inboxPrefix}.`)) {
            return respond(msg, spec, options, defaultEncoding, maxTimeoutMs, shutdown.signal);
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

interface Call {
  msg: ServiceMsg;
  encoding: Encoding;
  context: ReturnType<typeof createHandlerContext>;
  sent: number;
}

async function respond(
  msg: ServiceMsg,
  spec: MethodImplSpec,
  options: NatsServiceOptions,
  encoding: Encoding,
  maxTimeoutMs: number,
  shutdownSignal: AbortSignal,
) {
  let call: Call | undefined;
  try {
    const types = msg.headers?.values('Content-Type', Match.IgnoreCase) ?? [];
    if (types.length > 1) throw new ConnectError('Multiple Content-Type headers', Code.InvalidArgument);
    encoding = selectEncoding(spec.method.parent, types[0] ?? 'application/protobuf');
    const context = createHandlerContext({
      service: spec.method.parent,
      method: spec.method,
      protocolName: 'nats',
      requestMethod: 'PUB',
      url: `nats:///${msg.subject}`,
      requestHeader: fromNatsHeaders(msg.headers, options),
      timeoutMs: readTimeout(msg.headers, maxTimeoutMs),
      shutdownSignal,
    });
    call = { msg, encoding, context, sent: 0 };
    // A handler may ignore cancellation. End its RPC promptly and fence any late replies.
    const { signal } = context;
    signal.throwIfAborted();
    const aborted = new Promise<never>((_, reject) => {
      signal.addEventListener('abort', () => reject(signal.reason), { once: true });
    });
    await Promise.race([invoke(call, spec, options), aborted]);
  } catch (reason) {
    if (options.connection.isClosed()) return;
    const error = reason instanceof ConnectError ? reason : new ConnectError('Internal service error', Code.Internal);
    const { headers, data } = writeError(error, encoding, options);
    if (call) {
      const { responseHeader, responseTrailer } = call.context;
      const metadata = call.sent ? responseTrailer : appendHeaders(responseHeader, responseTrailer);
      for (const [name, values] of toNatsHeaders(metadata, options)) {
        for (const value of values) headers.append(name, value);
      }
    }
    try {
      sendError(msg, headers, data);
    } catch (cause) {
      if (!(cause instanceof InvalidArgumentError)) throw cause;
      // NATS rejected the oversized error locally. Keep its code and omit the details.
      const compact = writeError(
        new ConnectError('Service error exceeds NATS payload limit', error.code),
        encoding,
        options,
      );
      sendError(msg, compact.headers, compact.data);
    }
  } finally {
    call?.context.abort();
  }
}

function sendError(msg: ServiceMsg, headers: MsgHdrs, data: Uint8Array) {
  // respondError also increments the endpoint's native num_errors counter.
  msg.respondError(Number(headers.get(ServiceErrorCodeHeader)), headers.get(ServiceErrorHeader), data, { headers });
}

function send(msg: ServiceMsg, headers: MsgHdrs, data?: Uint8Array) {
  try {
    msg.respond(data, { headers });
  } catch (cause) {
    if (!(cause instanceof InvalidArgumentError)) throw cause;
    throw new ConnectError('Response exceeds NATS payload limit', Code.ResourceExhausted);
  }
}

async function invoke(call: Call, spec: MethodImplSpec, options: NatsServiceOptions) {
  const { msg, context, encoding } = call;
  let request;
  try {
    request = decode(spec.method.input, msg.data, encoding, options.registry);
  } catch {
    throw new ConnectError('Malformed request message', Code.InvalidArgument);
  }
  const run = transformInvokeImplementation(spec, context, options.interceptors ?? []);
  for await (const response of run(createAsyncIterable([request]))) {
    context.signal.throwIfAborted();
    const headers = call.sent === 0 ? toNatsHeaders(context.responseHeader, options) : natsHeaders();
    headers.set('Content-Type', encoding);
    if (spec.kind === 'unary') appendTrailers(headers, context.responseTrailer, options);
    send(msg, headers, encode(spec.method.output, response, encoding, options.registry));
    // Let I/O and deadlines run even for an immediately ready, unbounded generator.
    if (++call.sent % 64 === 0) await options.connection.flush();
  }
  if (spec.kind === 'server_streaming') {
    context.signal.throwIfAborted();
    const headers = toNatsHeaders(call.sent === 0 ? context.responseHeader : context.responseTrailer, options);
    if (call.sent === 0) appendTrailers(headers, context.responseTrailer, options);
    headers.set('grpc-status', '0');
    send(msg, headers);
  }
}
