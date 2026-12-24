/**
 * Function registry: maps function names to their handlers and options.
 */

import type { RetryPolicy } from "./retry.js";
import { assertRetryPolicyIdentity, defaultRetryPolicy } from "./retry.js";
import type {
  AnyWorkflowDefinition,
  WorkflowDefinition,
  WorkflowInputValidator,
} from "./definition.js";
import { validateFunctionVersion } from "./wire.js";

export interface RegisterOptions {
  /** Retry policy for this function. Defaults to Exponential(3 attempts). */
  retry?: RetryPolicy;
  /**
   * Whether running the function twice is safe. Defaults to true. A function
   * registered with `false` is reported as interrupted instead of re-run when
   * an earlier attempt started it and left no recorded outcome.
   */
  idempotent?: boolean;
  /**
   * Deployment function version this handler serves. Omit for the legacy
   * function name. Versions are opaque, case-sensitive tokens.
   */
  version?: string;
}

export interface RegisteredFn {
  name: string;
  /** Deployment function version; absent for a legacy registration. */
  version?: string;
  fn: (...args: unknown[]) => unknown;
  retry: RetryPolicy;
  idempotent: boolean;
  /** Present when this name was registered through a typed definition. */
  definition?: AnyWorkflowDefinition;
  /** Runtime boundary validator carried by the typed definition. */
  validate?: WorkflowInputValidator<unknown>;
}

export const RESERVED_PREFIX = "durable-nats:";
export const NOW_NAME = `${RESERVED_PREFIX}now`;
export const RANDOM_NAME = `${RESERVED_PREFIX}random`;
export const UUID_NAME = `${RESERVED_PREFIX}uuid`;

export class FunctionRegistry {
  private fns: Map<string, RegisteredFn> = new Map();

  register(name: string, fn: (...args: unknown[]) => unknown, opts: RegisterOptions = {}): void {
    if (opts.version !== undefined) validateFunctionVersion(opts.version);
    if (opts.retry !== undefined) assertRetryPolicyIdentity(opts.retry);
    this.assertNameAvailable(name);
    const key = registrationKey(name, opts.version);
    if (this.fns.get(key)?.definition !== undefined) {
      throw new Error(
        `cannot register ${registrationLabel(name, opts.version)}: a typed workflow definition is already registered under this name`,
      );
    }
    this.fns.set(key, {
      name,
      ...(opts.version !== undefined ? { version: opts.version } : {}),
      fn,
      retry: opts.retry ?? defaultRetryPolicy,
      idempotent: opts.idempotent ?? true,
    });
  }

  /**
   * Register a typed definition. Repeating the same definition object is
   * idempotent and keeps the first handler and options. A different
   * definition object, or a prior string registration, conflicts by name.
   */
  registerDefinition<Input, Output>(
    definition: WorkflowDefinition<Input, Output>,
    fn: (...args: unknown[]) => unknown,
    opts: RegisterOptions = {},
  ): void {
    const { name } = definition;
    const version = opts.version ?? definition.version;
    if (version !== undefined) validateFunctionVersion(version);
    if (opts.retry !== undefined) assertRetryPolicyIdentity(opts.retry);
    this.assertNameAvailable(name);

    const key = registrationKey(name, version);
    const existing = this.fns.get(key);
    const existingDefinition: unknown = existing?.definition;
    if (existingDefinition === definition) return;
    if (existingDefinition !== undefined) {
      throw new Error(
        `cannot register workflow ${registrationLabel(name, version)}: a different workflow definition is already registered`,
      );
    }
    if (existing !== undefined) {
      throw new Error(
        `cannot register workflow ${registrationLabel(name, version)}: the name is already used by a string-based registration`,
      );
    }

    const registered: RegisteredFn = {
      name,
      ...(version !== undefined ? { version } : {}),
      fn,
      retry: opts.retry ?? defaultRetryPolicy,
      idempotent: opts.idempotent ?? true,
      definition: definition as unknown as AnyWorkflowDefinition,
    };
    if (definition.validate !== undefined) {
      registered.validate = definition.validate as WorkflowInputValidator<unknown>;
    }
    this.fns.set(key, registered);
  }

  private assertNameAvailable(name: string): void {
    if (name.startsWith(RESERVED_PREFIX)) {
      throw new Error(`cannot register "${name}": the "${RESERVED_PREFIX}" prefix is reserved`);
    }
  }

  get(name: string, version?: string): RegisteredFn | undefined {
    return this.fns.get(registrationKey(name, version));
  }

  has(name: string, version?: string): boolean {
    return this.fns.has(registrationKey(name, version));
  }

  *entries(): IterableIterator<[string, RegisteredFn]> {
    for (const registered of this.fns.values()) {
      yield [registered.name, registered];
    }
  }

  /** Every registration, including the version dimension. */
  registrations(): IterableIterator<RegisteredFn> {
    return this.fns.values();
  }
}

function registrationKey(name: string, version: string | undefined): string {
  return JSON.stringify([name, version ?? null]);
}

function registrationLabel(name: string, version: string | undefined): string {
  return version === undefined ? `"${name}"` : `"${name}" version "${version}"`;
}
