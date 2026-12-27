import { MAX_HINT_LENGTH } from './domain/types';
import { ENVIRONMENT_VARIABLE_PATTERN } from './domain/vault';

export type FieldErrors<K extends string> = Partial<Record<K, string>>;

export function digitsOnly(value: string): string {
  return value.replaceAll(/[\s-]/g, '');
}

export function cardNumberError(value: string): string | undefined {
  const digits = digitsOnly(value);
  if (digits === '') return 'A card number is required.';
  if (!/^\d{12,19}$/.test(digits)) return 'Enter 12 to 19 digits.';
  return undefined;
}

export function securityCodeError(value: string): string | undefined {
  if (value.trim() === '') return 'A security code is required.';
  if (!/^\d{3,4}$/.test(value.trim())) return 'Enter 3 or 4 digits.';
  return undefined;
}

export interface ParsedExpiry {
  readonly month: number;
  readonly year: number;
}

/** Accepts MM/YY and MM/YYYY. */
export function parseExpiry(value: string): ParsedExpiry | undefined {
  const match = /^\s*(\d{1,2})\s*\/\s*(\d{2}|\d{4})\s*$/.exec(value);
  if (!match) return undefined;
  const month = Number(match[1]);
  const rawYear = Number(match[2]);
  const year = match[2]!.length === 2 ? 2000 + rawYear : rawYear;
  if (month < 1 || month > 12) return undefined;
  return { month, year };
}

export function expiryError(value: string): string | undefined {
  if (value.trim() === '') return 'An expiry date is required.';
  return parseExpiry(value) ? undefined : 'Use MM/YY.';
}

export function variableNameError(value: string): string | undefined {
  if (value.trim() === '') return 'A variable name is required.';
  if (!ENVIRONMENT_VARIABLE_PATTERN.test(value.trim())) {
    return 'Use letters, digits and underscores, not starting with a digit.';
  }
  return undefined;
}

export function hintError(value: string): string | undefined {
  return value.trim().length > MAX_HINT_LENGTH ? `A hint is at most ${MAX_HINT_LENGTH} characters.` : undefined;
}

export function requiredError(value: string, message: string): string | undefined {
  return value.trim() === '' ? message : undefined;
}

export function splitWebsites(primary: string, additional: string): readonly string[] {
  return [primary, ...additional.split(/[\n,]/)].map((site) => site.trim()).filter((site) => site !== '');
}

export function hasErrors(errors: Readonly<Record<string, string | undefined>>): boolean {
  return Object.values(errors).some((error) => error !== undefined);
}
