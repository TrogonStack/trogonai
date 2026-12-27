import type { CardCaptureInput } from '../client';
import type { UseFailureReason } from '../domain/types';

/*
 * Simulated Secret Store, Card Capture Processor, Payment Processor and trusted
 * use processors. Custody lives in private maps here, standing in for OpenBao and
 * the payment provider. Nothing in this file is reachable from a view.
 */

function randomId(prefix: string): string {
  return `${prefix}_${crypto.randomUUID().replaceAll('-', '').slice(0, 12)}`;
}

export type SecretWrite =
  | { readonly stored: true; readonly secretRef: string; readonly secretVersion: number }
  | { readonly stored: false };

export class SimulatedSecretStore {
  private readonly material = new Map<string, { version: number; values: Map<number, string> }>();
  available = true;

  write(value: string, existingRef?: string): SecretWrite {
    if (!this.available) return { stored: false };
    const secretRef = existingRef ?? randomId('sec');
    const entry = this.material.get(secretRef) ?? { version: 0, values: new Map<number, string>() };
    entry.version += 1;
    entry.values.set(entry.version, value);
    this.material.set(secretRef, entry);
    return { stored: true, secretRef, secretVersion: entry.version };
  }

  destroy(secretRef: string | undefined): void {
    if (secretRef !== undefined) this.material.delete(secretRef);
  }

  /** Test seam: does custody hold this exact plaintext? */
  holds(value: string): boolean {
    return [...this.material.values()].some((entry) => [...entry.values.values()].includes(value));
  }

  holdsRef(secretRef: string): boolean {
    return this.material.has(secretRef);
  }
}

export interface CardToken {
  readonly processorTokenRef: string;
  readonly lastFour: string;
  readonly expiryMonth: number;
  readonly expiryYear: number;
}

export type CardVerification = { readonly valid: true } | { readonly valid: false; readonly reason: string };

export class SimulatedCardProcessors {
  private readonly captures = new Map<string, CardCaptureInput>();
  private readonly tokens = new Map<string, { pan: string; expiryMonth: number; expiryYear: number }>();

  /** Card Capture Processor: accepts typed input and keeps the PAN and security code to itself. */
  capture(input: CardCaptureInput): string {
    const handle = randomId('cap');
    this.captures.set(handle, input);
    return handle;
  }

  hasCapture(handle: string): boolean {
    return this.captures.has(handle);
  }

  /** Tokenize hands PAN and security code to the payment processor and returns display facts only. */
  tokenize(handle: string): CardToken | undefined {
    const capture = this.captures.get(handle);
    if (!capture) return undefined;
    this.captures.delete(handle);
    const processorTokenRef = randomId('tok');
    this.tokens.set(processorTokenRef, {
      pan: capture.number,
      expiryMonth: capture.expiryMonth,
      expiryYear: capture.expiryYear,
    });
    return {
      processorTokenRef,
      lastFour: capture.number.slice(-4),
      expiryMonth: capture.expiryMonth,
      expiryYear: capture.expiryYear,
    };
  }

  /** A card ending 0000 is declined by the issuer; an expired card is inactive. */
  verify(processorTokenRef: string, now: Date): CardVerification {
    const token = this.tokens.get(processorTokenRef);
    if (!token) return { valid: false, reason: 'unknown_token' };
    if (token.pan.endsWith('0000')) return { valid: false, reason: 'declined_by_issuer' };
    if (isExpired(token.expiryMonth, token.expiryYear, now)) return { valid: false, reason: 'card_expired' };
    return { valid: true };
  }

  charge(
    processorTokenRef: string,
    now: Date,
  ): { readonly charged: true; readonly chargeRef: string } | { readonly charged: false } {
    const token = this.tokens.get(processorTokenRef);
    if (!token || isExpired(token.expiryMonth, token.expiryYear, now)) return { charged: false };
    return { charged: true, chargeRef: randomId('ch') };
  }

  discard(processorTokenRef: string | undefined): void {
    if (processorTokenRef !== undefined) this.tokens.delete(processorTokenRef);
  }

  holds(value: string): boolean {
    return (
      [...this.captures.values()].some((capture) => capture.number === value || capture.securityCode === value) ||
      [...this.tokens.values()].some((token) => token.pan === value)
    );
  }
}

export function isExpired(month: number, year: number, now: Date): boolean {
  return year < now.getUTCFullYear() || (year === now.getUTCFullYear() && month < now.getUTCMonth() + 1);
}

/** Trusted Fill, Sandbox Binding and Payment use processors. A test can make the next use fail. */
export class SimulatedUseProcessors {
  private nextFailure: UseFailureReason | undefined;

  failNext(reason: UseFailureReason | undefined): void {
    this.nextFailure = reason;
  }

  takeFailure(): UseFailureReason | undefined {
    const failure = this.nextFailure;
    this.nextFailure = undefined;
    return failure;
  }

  leaseId(): string {
    return randomId('lease');
  }
}
