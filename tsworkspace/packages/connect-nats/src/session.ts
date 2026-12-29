import { Code, ConnectError } from '@connectrpc/connect';
import {
  headers as natsHeaders,
  InvalidArgumentError,
  Match,
  type Msg,
  type MsgHdrs,
  type NatsConnection,
  PermissionViolationError,
} from '@nats-io/nats-core';

import { type InboxOptions, monitorConnection, type RequestStream } from './inbox.js';
import {
  callHeader,
  callRequestSubject,
  controlHeaders,
  createCallId,
  creditHeader,
  maxStreamWindow,
  negotiatedWindow,
  openCancelSubject,
  openHeaders,
  readControl,
  readCredit,
  readWindow,
  streamIdentity,
  tokenHeader,
  windowHeader,
} from './protocol.js';
import type { Encoding } from './wire.js';

const activeCalls = new WeakMap<NatsConnection, Set<string>>();

// A single writer waits for its peer to consume a message. Closing also
// wakes the writer, without accumulating an abort listener per message.
class Credits {
  private available: number;
  private wake?: () => void;
  private closed = false;

  constructor(private readonly window: number) {
    this.available = window;
  }

  grant(count: number) {
    if (this.available + count > this.window) {
      throw new ConnectError('NATS stream credit exceeded the negotiated window', Code.DataLoss);
    }
    this.available += count;
    this.wake?.();
    this.wake = undefined;
  }

  async take() {
    if (!this.closed && this.available === 0) {
      await new Promise<void>((resolve) => {
        this.wake = resolve;
      });
    }
    if (this.closed) return false;
    this.available--;
    return true;
  }

  close() {
    this.closed = true;
    this.wake?.();
  }
}

const credit = () => controlHeaders('credit', { [creditHeader]: '1' });

/** The inbox handles controls immediately, even when the application pauses reading replies. */
export function streamRequests(
  { connection, maxPendingMessages = 256 }: InboxOptions,
  methodSubject: string,
  input: AsyncIterable<Uint8Array>,
  encoding: Encoding,
  headers: MsgHdrs,
): RequestStream {
  const id = createCallId();
  const token = crypto.randomUUID();
  const subject = callRequestSubject(methodSubject, id);
  const limit = negotiatedWindow(maxPendingMessages, maxStreamWindow);
  openHeaders(id, token, limit, headers);
  let credits: Credits | undefined;
  let remaining = 0;
  let closed = false;
  let iterator: AsyncIterator<Uint8Array> | undefined;

  async function pump(window: Credits) {
    const dataHeaders = natsHeaders();
    dataHeaders.set('Content-Type', encoding);
    dataHeaders.set(tokenHeader, token);
    iterator = input[Symbol.asyncIterator]();
    while (await window.take()) {
      if (closed) return;
      const item = await iterator.next();
      if (closed) return;
      if (item.done) {
        iterator = undefined;
        connection.publish(subject, undefined, { headers: controlHeaders('end', { [tokenHeader]: token }) });
        return;
      }
      connection.publish(subject, item.value, { headers: dataHeaders });
    }
  }

  return {
    subject,
    cancelFrame() {
      const headers = controlHeaders('cancel', { [tokenHeader]: token });
      if (credits) return { subject, headers };
      headers.set(callHeader, id);
      return { subject: openCancelSubject(methodSubject), headers };
    },
    handle({ headers, data, status }, fail) {
      const verb = readControl(headers, data);
      if (verb && status !== undefined) throw new ConnectError('Conflicting NATS stream status', Code.DataLoss);
      if (!credits) {
        if (verb !== 'ack') throw new ConnectError('Invalid NATS stream handshake', Code.DataLoss);
        remaining = readWindow(headers, limit);
        credits = new Credits(remaining);
        void pump(credits).catch((cause) => {
          fail(
            cause instanceof InvalidArgumentError
              ? new ConnectError('NATS rejected the request payload', Code.ResourceExhausted)
              : ConnectError.from(cause),
          );
        });
        return true;
      }
      if (verb === 'credit') {
        credits.grant(readCredit(headers));
        return true;
      }
      if (verb === 'cancel') throw new ConnectError('NATS stream canceled', Code.Canceled);
      if (verb) throw new ConnectError('Unexpected NATS stream control', Code.DataLoss);
      if (status === undefined && --remaining < 0) {
        throw new ConnectError('Too many pending NATS replies', Code.ResourceExhausted);
      }
      return false;
    },
    consumed() {
      remaining++;
      const grant = credit();
      grant.set(tokenHeader, token);
      connection.publish(subject, undefined, { headers: grant });
    },
    close() {
      closed = true;
      credits?.close();
      // A user generator can be blocked on arbitrary work. Never await it during cleanup.
      void iterator?.return?.().catch(() => {});
    },
  };
}

export interface ServerStream {
  inputs(): AsyncGenerator<Uint8Array>;
  takeCredit(): Promise<void>;
  close(): void;
}

export async function acceptServerStream(
  { connection, maxPendingMessages = 256 }: InboxOptions,
  msg: Msg,
  methodSubject: string,
  encoding: Encoding,
  context: { signal: AbortSignal; abort(reason: ConnectError): void },
): Promise<ServerStream> {
  const { signal } = context;
  signal.throwIfAborted();
  if (readControl(msg.headers, msg.data) !== 'open' || !msg.reply) {
    throw new ConnectError('NATS stream requires an open request and reply inbox', Code.InvalidArgument);
  }
  const { subject, token } = streamIdentity(methodSubject, msg.headers);
  const window = negotiatedWindow(maxPendingMessages, readWindow(msg.headers));
  const active = activeCalls.get(connection) ?? new Set<string>();
  if (active.has(subject)) throw new ConnectError('NATS stream call id is already bound', Code.AlreadyExists);
  const credits = new Credits(window);
  const inputs: Uint8Array[] = [];
  let wake: (() => void) | undefined;
  let closed = false;
  let ended = false;
  let remaining = window;
  const inbox = msg.reply;
  const monitor = monitorConnection(connection);
  const pending = { subject: inbox, fail: (error: ConnectError) => context.abort(error) };

  const sub = connection.subscribe(subject, {
    callback: (error, incoming) => {
      if (closed) return;
      if (error) {
        context.abort(
          error instanceof PermissionViolationError
            ? new ConnectError('NATS subscription denied', Code.PermissionDenied)
            : new ConnectError('NATS connection unavailable', Code.Unavailable),
        );
        return;
      }
      // A publisher that knows the subject must not be able to alter or end the call.
      const tokens = incoming.headers?.values(tokenHeader, Match.IgnoreCase);
      if (tokens?.length !== 1 || tokens[0] !== token) return;
      try {
        const control = readControl(incoming.headers, incoming.data);
        if (control === 'credit') {
          credits.grant(readCredit(incoming.headers));
          return;
        }
        if (control === 'cancel') throw new ConnectError('NATS stream canceled', Code.Canceled);
        if (ended) throw new ConnectError('NATS stream input after half-close', Code.DataLoss);
        if (control === 'end') {
          ended = true;
        } else {
          if (control) throw new ConnectError('Unexpected NATS stream control', Code.DataLoss);
          const types = incoming.headers?.values('Content-Type', Match.IgnoreCase) ?? [];
          if (types.length > 1 || (types[0]?.toLowerCase() ?? 'application/protobuf') !== encoding) {
            throw new ConnectError('Unexpected NATS request content type', Code.DataLoss);
          }
          if (--remaining < 0) throw new ConnectError('Too many pending NATS stream inputs', Code.ResourceExhausted);
          inputs.push(incoming.data);
        }
        wake?.();
      } catch (cause) {
        context.abort(ConnectError.from(cause, Code.DataLoss));
      }
    },
  });

  function close() {
    if (closed) return;
    closed = true;
    signal.removeEventListener('abort', close);
    monitor.calls.delete(pending);
    active.delete(subject);
    sub.unsubscribe();
    credits.close();
    inputs.length = 0;
    wake?.();
  }

  activeCalls.set(connection, active);
  active.add(subject);
  signal.addEventListener('abort', close, { once: true });
  monitor.calls.add(pending);
  void sub.closed.then(() => {
    if (!closed) context.abort(new ConnectError('NATS subscription closed', Code.Unavailable));
  });

  // A stalled broker may never answer the flush. Respect shutdown, cancellation
  // and the call deadline even before the handler has started.
  let interrupt: () => void;
  const aborted = new Promise<void>((resolve) => {
    interrupt = () => resolve();
    signal.addEventListener('abort', interrupt, { once: true });
  });
  try {
    await Promise.race([connection.flush(), aborted]);
    signal.throwIfAborted();
    connection.publish(inbox, undefined, { headers: controlHeaders('ack', { [windowHeader]: String(window) }) });
  } catch (cause) {
    close();
    throw ConnectError.from(cause, Code.Unavailable);
  } finally {
    signal.removeEventListener('abort', interrupt!);
  }

  return {
    async *inputs() {
      while (true) {
        signal.throwIfAborted();
        const item = inputs.shift();
        if (item) {
          yield item;
          if (!closed && !ended) {
            remaining++;
            connection.publish(inbox, undefined, { headers: credit() });
          }
        } else if (ended || closed) return;
        else
          await new Promise<void>((resolve) => {
            wake = resolve;
          });
      }
    },
    async takeCredit() {
      if (!(await credits.take())) {
        signal.throwIfAborted();
        throw new ConnectError('NATS stream closed', Code.Canceled);
      }
    },
    close,
  };
}
