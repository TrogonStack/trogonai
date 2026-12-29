import { Code, ConnectError } from '@connectrpc/connect';
import {
  createInbox,
  InvalidArgumentError,
  type Msg,
  type MsgHdrs,
  type NatsConnection,
  PermissionViolationError,
} from '@nats-io/nats-core';

import { maxTimerMs, readTimeout } from './deadline.js';
import { inspectReply } from './wire.js';

type Reply = ReturnType<typeof inspectReply>;
type Pending = { subject: string; fail: (error: ConnectError) => void };
type CancelFrame = { subject: string; headers: MsgHdrs };
type Monitor = {
  connected: boolean;
  calls: Set<Pending>;
  canceled: Map<string, { frame: CancelFrame; expires: number; timer: ReturnType<typeof setTimeout> }>;
  confirming?: symbol;
};
const maxPendingCancels = 256;
const cancelRetryMs = 30_000;
const monitors = new WeakMap<NatsConnection, Monitor>();

function unavailable(cause?: unknown) {
  return new ConnectError('NATS connection unavailable', Code.Unavailable, undefined, undefined, cause);
}

function disconnected(monitor: Monitor) {
  monitor.connected = false;
  // A late flush from this connection must not clear a later dial's batch.
  monitor.confirming = undefined;
  for (const call of monitor.calls) call.fail(unavailable());
}

// NATS status iterators live until the connection closes. Share one per connection,
// including across multiple transports, and retain only outstanding calls.
export function monitorConnection(connection: NatsConnection): Monitor {
  const existing = monitors.get(connection);
  if (existing) return existing;
  const monitor: Monitor = {
    connected: !connection.isClosed(),
    calls: new Set(),
    canceled: new Map(),
  };
  monitors.set(connection, monitor);
  if (monitor.connected) {
    const stop = () => {
      disconnected(monitor);
      for (const subject of monitor.canceled.keys()) forgetCancel(monitor, subject);
    };
    void observe(connection, monitor).then(stop, stop);
  }
  return monitor;
}

function sendCancel(connection: NatsConnection, { subject, headers }: CancelFrame) {
  try {
    connection.publish(subject, undefined, { headers });
  } catch {
    // The responder deadline bounds the call if the broker cannot deliver cancellation.
  }
}

function forgetCancel(monitor: Monitor, subject: string) {
  clearTimeout(monitor.canceled.get(subject)?.timer);
  monitor.canceled.delete(subject);
}

// A disconnect can precede its status event. Only the broker's PONG confirms
// that a buffered cancel survived. Share one outstanding flush across calls.
async function confirmCancels(connection: NatsConnection, monitor: Monitor) {
  if (monitor.confirming || !monitor.canceled.size) return;
  const confirmation = Symbol();
  monitor.confirming = confirmation;
  try {
    while (monitor.connected && monitor.canceled.size) {
      const batch = [...monitor.canceled.keys()];
      await connection.flush();
      if (monitor.confirming !== confirmation) return;
      for (const subject of batch) forgetCancel(monitor, subject);
    }
  } catch {
    // A failed dial resets buffered writes and rejects the pending flush.
  } finally {
    if (monitor.confirming === confirmation) monitor.confirming = undefined;
  }
}

function cancelStream(connection: NatsConnection, monitor: Monitor, requests: RequestStream, deadline: number) {
  // Calls canceled before ack share a destination, but each needs its own retry.
  const { subject } = requests;
  const frame = requests.cancelFrame();
  const now = performance.now();
  const expires = Math.min(deadline, now + cancelRetryMs);
  if (expires > now) {
    if (monitor.canceled.size >= maxPendingCancels) forgetCancel(monitor, monitor.canceled.keys().next().value!);
    const timer = setTimeout(() => monitor.canceled.delete(subject), Math.ceil(expires - now));
    monitor.canceled.set(subject, { frame, expires, timer });
  }
  if (monitor.connected) {
    sendCancel(connection, frame);
    void confirmCancels(connection, monitor);
  }
}

async function observe(connection: NatsConnection, monitor: Monitor) {
  for await (const event of connection.status()) {
    if (event.type === 'close') return;
    if (event.type === 'disconnect' || event.type === 'reconnecting') {
      disconnected(monitor);
    } else if (event.type === 'reconnect') {
      monitor.connected = true;
      // NATS.js resets pending writes on each dial. Only retry cancellation, never RPC data.
      for (const [subject, { frame, expires }] of monitor.canceled) {
        if (expires <= performance.now() || connection.isDraining() || connection.isClosed()) {
          forgetCancel(monitor, subject);
        } else {
          sendCancel(connection, frame);
        }
      }
      void confirmCancels(connection, monitor);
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
}

export interface RequestStream {
  readonly subject: string;
  cancelFrame(): CancelFrame;
  handle(reply: Reply, fail: (error: ConnectError) => void): boolean;
  consumed(): void;
  close(): void;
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
  requests?: RequestStream,
): AsyncGenerator<Reply> {
  signal.throwIfAborted();
  const monitor = monitorConnection(connection);
  if (!monitor.connected || connection.isClosed() || connection.isDraining()) throw unavailable();
  const deadline = requests ? performance.now() + readTimeout(headers, maxTimerMs) : 0;
  const reply = createInbox(inboxPrefix);

  const queue: Reply[] = [];
  let wake: (() => void) | undefined;
  let failure: ConnectError | undefined;
  let finished = false;
  let published = false;
  const call = { subject, fail };
  const inputs = requests && { subject: requests.subject, fail };
  const abort = () => fail(ConnectError.from(signal.reason, Code.Canceled));

  function close(cancel = true) {
    if (finished) return;
    finished = true;
    signal.removeEventListener('abort', abort);
    monitor.calls.delete(call);
    if (inputs) monitor.calls.delete(inputs);
    sub.unsubscribe();
    requests?.close();
    if (cancel && published && requests && !connection.isClosed() && !connection.isDraining()) {
      cancelStream(connection, monitor, requests, deadline);
    }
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
    let response: Reply;
    try {
      response = inspectReply(msg);
      // A micro error is terminal even if a conflicting control header is present.
      if (requests && !response.failed && requests.handle(response, fail)) return;
    } catch (cause) {
      fail(
        cause instanceof ConnectError
          ? cause
          : new ConnectError('Malformed NATS reply headers', Code.DataLoss, undefined, undefined, cause),
      );
      return;
    }
    const terminal = !stream || response.failed || response.status !== undefined;
    // A full data window must still admit one terminal status or service error.
    if (queue.length >= maxPendingMessages && !(requests && terminal)) {
      fail(new ConnectError('Too many pending NATS replies', Code.ResourceExhausted));
      return;
    }
    queue.push(response);
    if (terminal) close(false);
    wake?.();
  }

  // SUB and PUB share the ordered connection. A fast first reply cannot outrun the subscription.
  const sub = connection.subscribe(reply, { callback: receive });
  void sub.closed.then((error) => {
    if (!finished) fail(unavailable(error));
  });
  monitor.calls.add(call);
  if (inputs) monitor.calls.add(inputs);
  signal.addEventListener('abort', abort, { once: true });
  try {
    connection.publish(subject, data, { reply, headers });
    published = true;
    while (true) {
      if (failure) throw failure;
      const msg = queue.shift();
      if (msg) {
        yield msg;
        if (!finished) requests?.consumed();
      } else if (finished) return;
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
