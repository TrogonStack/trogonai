import { Code, ConnectError } from '@connectrpc/connect';
import { headers, Match, type MsgHdrs } from '@nats-io/nats-core';

const streamHeader = 'Nats-Rpc-Stream';
export const callHeader = 'Nats-Rpc-Call';
export const tokenHeader = 'Nats-Rpc-Token';
export const windowHeader = 'Nats-Rpc-Window';
export const creditHeader = 'Nats-Rpc-Credit';
const streamToken = '_rpc';
export const maxStreamWindow = 65_536;

type StreamVerb = 'open' | 'ack' | 'end' | 'cancel' | 'credit';

const verbs = new Set<StreamVerb>(['open', 'ack', 'end', 'cancel', 'credit']);
const callIdPattern = /^[A-Za-z0-9_-]{8,64}$/;
const countPattern = /^[1-9][0-9]*$/;

function dataLoss(reason: string): never {
  throw new ConnectError(reason, Code.DataLoss);
}

function invalid(reason: string): never {
  throw new ConnectError(reason, Code.InvalidArgument);
}

function single(source: MsgHdrs | undefined, name: string): string | undefined {
  if (!source) return;
  const values = source.values(name, Match.IgnoreCase);
  if (!values.length) return;
  if (values.length !== 1) dataLoss(`Repeated ${name}`);
  return values[0];
}

function parseCount(value: string, name: string, max: number): number {
  if (!countPattern.test(value)) dataLoss(`Invalid ${name}`);
  const count = Number(value);
  if (!Number.isSafeInteger(count) || count < 1 || count > max) dataLoss(`Invalid ${name}`);
  return count;
}

export function createCallId(): string {
  return crypto.randomUUID();
}

function assertCallId(callId: string): string {
  if (!callIdPattern.test(callId)) invalid('Invalid NATS stream call id');
  return callId;
}

/** Per-call input subject. The client derives it locally and never trusts a reply to name it. */
export function callRequestSubject(methodSubject: string, callId: string): string {
  return `${methodSubject}.${streamToken}.${assertCallId(callId)}`;
}

// "cancel" is shorter than any valid call id and cannot collide with a data subject.
export function openCancelSubject(methodSubject: string): string {
  return `${methodSubject}.${streamToken}.cancel`;
}

/** A publish grant for a stream covers exactly {methodSubject}._rpc.*. */
export function streamControlParent(subject: string): string | undefined {
  const marker = `.${streamToken}.`;
  const index = subject.lastIndexOf(marker);
  if (index > 0 && !subject.includes('.', index + marker.length)) return subject.slice(0, index);
  return undefined;
}

export function readControl(source: MsgHdrs | undefined, data: Uint8Array): StreamVerb | undefined {
  const verb = single(source, streamHeader);
  if (verb === undefined) return;
  if (!verbs.has(verb as StreamVerb)) dataLoss('Unknown NATS stream control');
  if (data.length !== 0) dataLoss('NATS stream control must be empty');
  return verb as StreamVerb;
}

export function hasStreamControl(source: MsgHdrs | undefined): boolean {
  return (source?.values(streamHeader, Match.IgnoreCase).length ?? 0) > 0;
}

export function readCallId(source: MsgHdrs | undefined): string {
  const value = single(source, callHeader);
  if (!value) invalid('Missing NATS stream call id');
  return assertCallId(value);
}

export function readStreamToken(source: MsgHdrs | undefined, callId: string): string {
  const tokens = source?.values(tokenHeader, Match.IgnoreCase);
  const token = tokens?.length === 1 ? tokens[0] : undefined;
  if (
    !token ||
    token === callId ||
    !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(token)
  ) {
    invalid('Invalid NATS stream token');
  }
  return token;
}

export function streamIdentity(methodSubject: string, headers: MsgHdrs | undefined) {
  const id = readCallId(headers);
  return { subject: callRequestSubject(methodSubject, id), token: readStreamToken(headers, id) };
}

export function readWindow(source: MsgHdrs | undefined, max = maxStreamWindow): number {
  const value = single(source, windowHeader);
  if (value === undefined) dataLoss('Missing NATS stream window');
  return parseCount(value, windowHeader, max);
}

export function readCredit(source: MsgHdrs | undefined, max = maxStreamWindow): number {
  const value = single(source, creditHeader);
  if (value === undefined) dataLoss('Missing NATS stream credit');
  return parseCount(value, creditHeader, max);
}

export function controlHeaders(verb: StreamVerb, extra: Record<string, string> = {}): MsgHdrs {
  const target = headers();
  target.set(streamHeader, verb);
  for (const [name, value] of Object.entries(extra)) target.set(name, value);
  return target;
}

export function openHeaders(callId: string, token: string, window: number, base: MsgHdrs): MsgHdrs {
  base.set(streamHeader, 'open');
  base.set(callHeader, assertCallId(callId));
  base.set(tokenHeader, token);
  base.set(windowHeader, String(window));
  return base;
}

export function negotiatedWindow(local: number, remote: number): number {
  if (!Number.isSafeInteger(local) || local < 1) invalid('Invalid pending message limit');
  return Math.min(local, remote, maxStreamWindow);
}
