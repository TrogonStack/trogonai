import { Code, ConnectError } from '@connectrpc/connect';
import { parseTimeout } from '@connectrpc/connect/protocol-grpc';
import { Match, type MsgHdrs } from '@nats-io/nats-core';

export const maxTimerMs = 0x7fffffff;

export function readTimeout(headers: MsgHdrs | undefined, maxMs: number): number {
  const values = headers?.values('grpc-timeout', Match.IgnoreCase) ?? [];
  if (values.length > 1) throw new ConnectError('Multiple grpc-timeout values', Code.InvalidArgument);
  const { error, timeoutMs } = parseTimeout(values[0] ?? null, Number.MAX_SAFE_INTEGER);
  if (error) throw error;
  if (timeoutMs === 0) throw new ConnectError('RPC deadline exceeded', Code.DeadlineExceeded);
  return Math.min(maxMs, Math.ceil(timeoutMs ?? maxMs));
}

export function remainingTimeout(deadline: number): string {
  const ms = Math.ceil(deadline - performance.now());
  if (ms <= 0) throw new ConnectError('RPC deadline exceeded', Code.DeadlineExceeded);
  // grpc-timeout allows eight digits. Round whole seconds down to stay within the timer budget.
  return ms <= 99_999_999 ? `${ms}m` : `${Math.floor(ms / 1000)}S`;
}
