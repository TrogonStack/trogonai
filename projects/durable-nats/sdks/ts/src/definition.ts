import type { Context } from "./context.js";
import type { Effect } from "./coroutine.js";
import { WorkflowInputValidationError } from "./errors.js";

/** A structural schema contract compatible with libraries such as Zod. */
export interface WorkflowInputSchema<Input> {
  parse(input: unknown): Input;
}

/**
 * Runtime input validation for a typed workflow.
 *
 * A function returns `false` or throws to reject input. Returning `true` or
 * `undefined` accepts the original value. A schema object returns the parsed
 * value, which may normalize the input before the handler receives it.
 */
export type WorkflowInputValidator<Input> =
  | ((input: unknown) => input is Input)
  | ((input: unknown) => boolean | void)
  | WorkflowInputSchema<Input>;

export type WorkflowHandler<Input, Output> = (
  ctx: Context,
  input: Input,
) => Output | Promise<Output> | Generator<Effect, Output, unknown>;

export interface WorkflowDefinition<
  Input = unknown,
  Output = unknown,
  Name extends string = string,
> {
  readonly name: Name;
  /** Deployment function version. Omit for a legacy function name. */
  readonly version?: string;
  readonly handler?: (ctx: Context, input: Input) => unknown;
  readonly validate?: WorkflowInputValidator<Input>;
  /** Type-level carrier used to infer the contract at call sites. */
  readonly __workflowTypes?: { input: Input; output: Output };
}

export interface WorkflowDefinitionSettings<Input> {
  /** Deployment function version used by registration and starts. */
  version?: string;
  validate?: WorkflowInputValidator<Input>;
}

export interface WorkflowDefinitionOptions<
  Name extends string,
  Input,
> extends WorkflowDefinitionSettings<Input> {
  name: Name;
}

export interface WorkflowHandlerDefinitionOptions<
  Name extends string,
  Input,
  Result,
> extends WorkflowDefinitionSettings<Input> {
  name: Name;
  handler: (ctx: Context, input: Input) => Result;
}

export type WorkflowResult<Result> =
  Result extends Generator<infer _Yield, infer Output, infer _Next> ? Output :
  Result extends AsyncGenerator<infer _Yield, infer Output, infer _Next> ? Output :
  Result extends Promise<infer Output> ? Output :
  Result;

export type WorkflowInputOf<Definition> =
  Definition extends WorkflowDefinition<infer Input, infer _Output, infer _Name> ? Input : never;

export type WorkflowOutputOf<Definition> =
  Definition extends WorkflowDefinition<infer _Input, infer Output, infer _Name> ? Output : never;

export type AnyWorkflowDefinition = WorkflowDefinition<any, any, string>;

const definitions = new WeakSet<object>();

function brand<Definition extends object>(definition: Definition): Definition {
  definitions.add(definition);
  return definition;
}

/**
 * Define one typed workflow contract shared by registration, start, and child
 * calls. The handler-carrying form infers its input and output types.
 */
export function defineWorkflow<const Name extends string, Input, Result>(
  options: WorkflowHandlerDefinitionOptions<Name, Input, Result>,
): WorkflowDefinition<Input, WorkflowResult<Result>, Name> & {
  readonly handler: (ctx: Context, input: Input) => Result;
};
export function defineWorkflow<
  Input,
  Output = unknown,
  const Name extends string = string,
>(
  options: WorkflowDefinitionOptions<Name, Input>,
): WorkflowDefinition<Input, Output, Name>;
export function defineWorkflow<
  Input,
  Output = unknown,
  const Name extends string = string,
>(
  name: Name,
  options?: WorkflowDefinitionSettings<Input>,
): WorkflowDefinition<Input, Output, Name>;
export function defineWorkflow(
  nameOrOptions: string | WorkflowDefinitionOptions<string, unknown>,
  settings: WorkflowDefinitionSettings<unknown> = {},
): WorkflowDefinition<unknown, unknown, string> {
  const options = typeof nameOrOptions === "string"
    ? { name: nameOrOptions, ...settings }
    : nameOrOptions;
  const definition = {
    name: options.name,
    ...(options.version !== undefined ? { version: options.version } : {}),
    ...("handler" in options ? { handler: options.handler } : {}),
    ...(options.validate !== undefined ? { validate: options.validate } : {}),
  };
  return brand(definition as WorkflowDefinition<unknown, unknown, string>);
}

export function isWorkflowDefinition(value: unknown): value is AnyWorkflowDefinition {
  return typeof value === "object" && value !== null && definitions.has(value);
}

/**
 * Apply a typed definition's boundary validator to the decoded argument list.
 * Typed calls carry exactly one argument. String-based callers must use the
 * same one-element shape when the target definition has a validator.
 */
export function validateWorkflowInput(
  workflowName: string,
  validator: WorkflowInputValidator<unknown> | undefined,
  args: readonly unknown[],
): unknown[] {
  if (validator === undefined) return [...args];
  if (args.length !== 1) {
    throw new WorkflowInputValidationError(
      workflowName,
      `expected exactly one input argument, received ${args.length}`,
    );
  }

  const input = args[0];
  if (typeof validator === "function") {
    let accepted: boolean | void;
    try {
      accepted = validator(input);
    } catch (cause) {
      if (cause instanceof WorkflowInputValidationError) throw cause;
      throw new WorkflowInputValidationError(workflowName, cause);
    }
    if (accepted === false) {
      throw new WorkflowInputValidationError(workflowName, "the input validator returned false");
    }
    return [input];
  }

  try {
    return [validator.parse(input)];
  } catch (cause) {
    if (cause instanceof WorkflowInputValidationError) throw cause;
    throw new WorkflowInputValidationError(workflowName, cause);
  }
}
