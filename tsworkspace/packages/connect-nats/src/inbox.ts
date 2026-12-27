import { Code, ConnectError } from '@connectrpc/connect';
import {
  createInbox,
  InvalidArgumentError,
  type Msg,
  type MsgHdrs,
  type NatsConnection,
  PermissionViolationError,
} from '@nats-io/nats-core';

import { inspectReply } from './wire.js';

type Reply = ReturnType<typeof inspectReply>;
type Pending = { subject: string; fail: (error: ConnectError) => void };
type Monitor = { connected: boolean; calls: Set<Pending> };
const monitors = new WeakMap<NatsConnection, Monitor>();

function unavailable(cause?: unknown) {
  return new ConnectError('NATS connection unavailable', Code.Unavailable, undefined, undefined, cause);
}

function disconnected(monitor: Monitor) {
  monitor.connected = false;
  for (const call of monitor.calls) call.fail(unavailable());
}

// NATS status iterators live until the connection closes. Share one per connection,
// including across multiple transports, and retain only outstanding calls.
export function monitorConnection(connection: NatsConnection): Monitor {
  const existing = monitors.get(connection);
  if (existing) return existing;
  const monitor: Monitor = { connected: !connection.isClosed(), calls: new Set() };
  monitors.set(connection, monitor);
  if (monitor.connected) void observe(connection, monitor).catch(() => disconnected(monitor));
  return monitor;
}

async function observe(connection: NatsConnection, monitor: Monitor) {
  for await (const event of connection.status()) {
    if (event.type === 'disconnect' || event.type === 'close' || event.type === 'reconnecting') {
      disconnected(monitor);
    } else if (event.type === 'reconnect') {
      monitor.connected = true;
    } else if (
      event.type === 'error' &&
      event.error instanceof PermissionViolationError &&
      event.error.operation === 'publish'
    ) {
      for (const call of monitor.calls) {
        if (call.subject === event.error.subject)
          call.fail(new ConnectError('NATS publish denied', Code.PermissionDenied));
      }
    }
  }
  disconnected(monitor);
}

export interface InboxOptions {
  /** A caller-owned NATS.js connection. */
  connection: NatsConnection;
  /** Match the inbox namespace granted to this principal. Defaults to _INBOX. */
  inboxPrefix?: string;
  /** Maximum unread replies per call. Defaults to 256. */
  maxPendingMessages?: number;
}

export async function* replies(
  { connection, inboxPrefix, maxPendingMessages = 256 }: InboxOptions,
  subject: string,
  data: Uint8Array,
  headers: MsgHdrs,
  signal: AbortSignal,
  stream: boolean,
): AsyncGenerator<Reply> {
  signal.throwIfAborted();
  const monitor = monitorConnection(connection);
  if (!monitor.connected || connection.isClosed() || connection.isDraining()) throw unavailable();
  const reply = createInbox(inboxPrefix);

  const queue: Reply[] = [];
  let wake: (() => void) | undefined;
  let failure: ConnectError | undefined;
  let finished = false;
  const call = { subject, fail };
  const abort = () => fail(ConnectError.from(signal.reason, Code.Canceled));

  function close() {
    if (finished) return;
    finished = true;
    signal.removeEventListener('abort', abort);
    monitor.calls.delete(call);
    sub.unsubscribe();
    wake?.();
  }

  function fail(error: ConnectError) {
    if (finished) return;
    failure = error;
    close();
  }

  function receive(error: Error | null, msg: Msg) {
    if (finished) return;
    if (error) {
      fail(
        error instanceof PermissionViolationError
          ? new ConnectError('NATS subscription denied', Code.PermissionDenied)
          : unavailable(error),
      );
      return;
    }
    if (queue.length >= maxPendingMessages) {
      fail(new ConnectError('Too many pending NATS replies', Code.ResourceExhausted));
      return;
    }
    let response: Reply;
    try {
      response = inspectReply(msg);
    } catch (cause) {
      fail(new ConnectError('Malformed NATS reply headers', Code.DataLoss, undefined, undefined, cause));
      return;
    }
    queue.push(response);
    if (!stream || response.failed || response.status !== undefined) close();
    wake?.();
  }

  // SUB and PUB share the ordered connection. A fast first reply cannot outrun the subscription.
  const sub = connection.subscribe(reply, { callback: receive });
  void sub.closed.then((error) => {
    if (!finished) fail(unavailable(error));
  });
  monitor.calls.add(call);
  signal.addEventListener('abort', abort, { once: true });
  try {
    connection.publish(subject, data, { reply, headers });
    while (true) {
      if (failure) throw failure;
      const msg = queue.shift();
      if (msg) yield msg;
      else if (finished) return;
      else
        await new Promise<void>((resolve) => {
          wake = resolve;
        });
    }
  } catch (cause) {
    if (cause instanceof ConnectError) throw cause;
    if (cause instanceof InvalidArgumentError)
      throw new ConnectError('NATS rejected the request payload', Code.ResourceExhausted);
    throw unavailable(cause);
  } finally {
    close();
  }
}
