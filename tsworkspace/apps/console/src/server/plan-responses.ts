import { z } from 'zod';

type PlanLimit = 'quota' | 'usage-limit' | 'rate-limit';
type PlanError =
  | 'reconnect'
  | 'auth-recovered'
  | 'auth-unavailable'
  | 'auth-rejected'
  | 'unavailable'
  | 'rejected'
  | 'incomplete'
  | 'invalid'
  | 'payment-required'
  | PlanLimit;

type IncompleteReason =
  | 'provider'
  | 'relay'
  | 'format'
  | 'media-type'
  | 'missing-type'
  | 'unsupported-type'
  | 'json'
  | 'event'
  | 'output'
  | 'too-large'
  | 'encoding'
  | 'truncated'
  | 'timeout'
  | 'mismatch';

export class PlanRequestError extends Error {
  readonly kind: PlanError;

  readonly reason?: IncompleteReason;

  readonly httpStatus?: number;

  readonly partial?: PartialResponse;

  constructor(kind: PlanError, reason?: IncompleteReason, httpStatus?: number, partial?: PartialResponse) {
    super(kind);
    this.kind = kind;
    this.reason = reason;
    this.httpStatus = httpStatus;
    this.partial = partial;
  }
}

export class PlanTransferError extends PlanRequestError {
  readonly transport: 'cancelled' | 'interrupted' | 'timeout';

  constructor(transport: PlanTransferError['transport'], status?: number) {
    const reason = transport === 'interrupted' ? 'truncated' : transport === 'timeout' ? 'timeout' : undefined;
    super('incomplete', reason, status);
    this.transport = transport;
  }

  static aborted(signal: AbortSignal, status?: number) {
    return new PlanTransferError(signal.reason?.name === 'TimeoutError' ? 'timeout' : 'cancelled', status);
  }
}

const modelId = z
  .string()
  .min(1)
  .max(256)
  .regex(/^[!-~]+$/);
const answerBytes = 4 * 1024 * 1024;
// Plan catalogs include per-model instructions. Retain only selectable IDs.
const catalogBytes = 8 * 1024 * 1024;
const catalog = z.union([
  z
    .object({ models: z.array(z.object({ slug: modelId, visibility: z.string().optional() })).max(4096) })
    .transform(({ models }) =>
      models.filter(({ visibility }) => visibility === undefined || visibility === 'list').map(({ slug }) => slug),
    ),
  z
    .object({ models: z.never().optional(), data: z.array(z.object({ id: modelId })).max(4096) })
    .transform(({ data }) => data.map(({ id }) => id)),
]);
const event = z.looseObject({ type: z.string().min(1).optional() });
const document = z.looseObject({ status: z.string().optional(), object: z.string().optional() });
const identity = z.object({ id: z.string().min(1).nullish(), model: modelId.nullish() });
const part = z
  .object({ type: z.string().min(1), text: z.string().optional() })
  .refine((part) => part.type !== 'output_text' || part.text !== undefined);
const outputItem = z.union([
  z.object({
    type: z.literal('message'),
    role: z.literal('assistant'),
    status: z.literal('completed').nullish(),
    error: z.null().optional(),
    content: z.array(part).nullish(),
  }),
  // A non-message item can signal completion, but its payload stays out of the viewer.
  z
    .object({
      type: z
        .string()
        .min(1)
        .refine((type) => type !== 'message' && type !== 'error'),
      status: z
        .string()
        .refine((status) => !['failed', 'incomplete', 'cancelled', 'in_progress'].includes(status))
        .nullish(),
      error: z.null().optional(),
    })
    .transform(() => null),
]);
const tokenCount = z.int().nonnegative().optional().catch(undefined);
const usage = z.object({ input_tokens: tokenCount, output_tokens: tokenCount }).optional().catch(undefined);
const partialResponse = z.object({ usage }).catch({});
type PartialResponse = z.infer<typeof partialResponse>;
const completed = identity.extend({
  object: z.literal('response').optional(),
  status: z.literal('completed').optional(),
  incomplete_details: z.null().optional(),
  error: z.null().optional(),
  output: z.array(outputItem).nullish(),
  usage,
});

export type PlanCompletion = {
  outputKind: 'text' | 'non_text' | 'empty';
  usage: z.infer<typeof usage>;
};

const index = z.number().int().nonnegative().default(0);
const position = z.object({ output_index: index, content_index: index });

const diagnostic = z.object({ code: z.string().nullish(), type: z.string().nullish() });
const refusal = diagnostic.extend({
  error: diagnostic.nullish(),
  response: z.object({ error: diagnostic.nullish() }).nullish(),
});

function planLimit(value: unknown): PlanLimit | undefined {
  const parsed = refusal.safeParse(value);
  if (!parsed.success) return;
  const { data } = parsed;
  for (const item of [data, data.error, data.response?.error]) {
    if (!item) continue;
    for (const code of [item.code, item.type]) {
      switch (code) {
        case 'insufficient_quota':
        case 'credit_balance_exhausted':
          return 'quota';
        case 'usage_limit_reached':
          return 'usage-limit';
        case 'rate_limit_exceeded':
          return 'rate-limit';
      }
    }
  }
}

class ProviderFailure extends PlanRequestError {
  constructor(payload: unknown, partial?: PartialResponse) {
    const limit = planLimit(payload);
    super(limit ?? 'incomplete', limit ? undefined : 'provider', undefined, partial);
  }
}

async function refusalKind(response: Response): Promise<PlanError> {
  const { status } = response;
  if (status >= 400 && status < 500 && status !== 401) {
    try {
      const limit = planLimit(await readJson(response, 16 * 1024));
      if (limit) return limit;
    } catch {
      // Malformed or oversized diagnostics must not hide the HTTP status.
    }
    if (status === 429) return 'rate-limit';
    if (status === 402) return 'payment-required';
  } else {
    void response.body?.cancel().catch(() => {});
  }
  if (status === 401) {
    switch (response.headers.get('x-trogonai-recovery')) {
      case 'reconnect':
        return 'reconnect';
      case 'recovered':
        return 'auth-recovered';
      case 'rejected':
        return 'auth-rejected';
      default:
        return 'auth-unavailable';
    }
  }
  if (status >= 400 && status < 500 && status !== 408) return 'rejected';
  return 'unavailable';
}

type Request = () => Promise<Response>;

async function request(send: Request) {
  const response = await send();
  const rejected = response.headers.get('trogon-relay-rejected-status');
  if (response.status === 502 && rejected && /^[2-5]\d\d$/.test(rejected)) {
    void response.body?.cancel().catch(() => {});
    throw new PlanRequestError('incomplete', 'relay', response.status);
  }
  if (response.status !== 200) {
    const kind = await refusalKind(response);
    throw new PlanRequestError(kind, undefined, response.status);
  }
  return response;
}

async function* chunks(response: Response, limit: number) {
  const reader = response.body?.getReader();
  if (!reader) throw new Error('Missing body');
  const decoder = new TextDecoder('utf-8', { fatal: true });
  function decode(value?: Uint8Array) {
    try {
      return decoder.decode(value, { stream: value !== undefined });
    } catch {
      throw new PlanRequestError('invalid', 'encoding');
    }
  }
  try {
    while (true) {
      const { done, value } = await reader.read().catch(() => {
        throw new PlanTransferError('interrupted', response.status);
      });
      if (done) break;
      limit -= value.byteLength;
      if (limit < 0) throw new PlanRequestError('invalid', 'too-large');
      yield decode(value);
    }
    yield decode();
  } finally {
    void reader.cancel().catch(() => {});
  }
}

export async function readJson(response: Response, limit: number): Promise<unknown> {
  let json = '';
  for await (const chunk of chunks(response, limit)) json += chunk;
  return JSON.parse(json);
}

export async function planModels(send: Request): Promise<string[]> {
  let response;
  try {
    response = await request(send);
    return [...new Set(catalog.parse(await readJson(response, catalogBytes)))];
  } catch (error) {
    if (error instanceof PlanRequestError && error.httpStatus) throw error;
    const invalid = error instanceof SyntaxError || error instanceof z.ZodError || error instanceof PlanRequestError;
    throw new PlanRequestError(invalid ? 'invalid' : 'unavailable', undefined, response?.status);
  }
}

async function* lines(source: AsyncIterable<string>) {
  let pending = '';
  let afterCR = false;
  for await (const chunk of source) {
    let start = 0;
    for (let index = 0; index < chunk.length; index++) {
      const char = chunk[index];
      const continuation = afterCR && char === '\n';
      afterCR = char === '\r';
      if (char !== '\r' && char !== '\n') continue;
      if (!continuation) yield pending + chunk.slice(start, index);
      pending = '';
      start = index + 1;
    }
    pending += chunk.slice(start);
  }
  if (pending) yield pending;
}

function messageText(item: z.infer<typeof outputItem>) {
  return (
    item?.content
      ?.filter((part) => part.type === 'output_text')
      .map((part) => part.text)
      .join('') ?? ''
  );
}

function nonTextItem(item: z.infer<typeof outputItem>) {
  return item === null || item.content?.some((part) => part.type !== 'output_text') === true;
}

function ordered<T>(entries: Map<number, T>, text: (entry: T) => string) {
  return [...entries]
    .sort(([a], [b]) => a - b)
    .map(([, entry]) => text(entry))
    .join('');
}

type TextPart = { text: string; done: boolean };
type Message = { parts: Map<number, TextPart>; final?: string };
type OnDelta = (text: string) => Promise<void>;

// Plan streams may finish with only usage and an ID. Completed items supersede
// their individual parts, and a populated final output supersedes both.
class AnswerStream {
  private created?: z.infer<typeof identity>;
  private messages = new Map<number, Message>();
  private nonText = false;

  private message(index: number) {
    let value = this.messages.get(index);
    if (!value) {
      value = { parts: new Map() };
      this.messages.set(index, value);
    }
    return value;
  }

  accept(frame: z.infer<typeof event>, requested: string) {
    switch (frame.type) {
      case 'error':
      case 'response.failed':
        throw new ProviderFailure(frame);
      case 'response.incomplete':
      case 'response.cancelled':
        throw new ProviderFailure(frame, partialResponse.parse(frame.response));
      case 'response.created':
        if (this.created || this.messages.size) throw new PlanRequestError('incomplete', 'mismatch');
        this.created = identity.parse(frame.response);
        break;
      case 'response.output_text.delta':
      case 'response.output_text.done':
      case 'response.content_part.done': {
        const { output_index, content_index } = position.parse(frame);
        const delta = frame.type === 'response.output_text.delta';
        let value: unknown = delta ? frame.delta : frame.text;
        if (frame.type === 'response.content_part.done') {
          const content = part.parse(frame.part);
          if (content.type !== 'output_text') {
            this.nonText = true;
            break;
          }
          value = content.text;
        }
        const text = z.string().parse(value);
        const message = this.message(output_index);
        const previous = message.parts.get(content_index);
        if (previous?.done || message.final !== undefined) break;
        message.parts.set(content_index, { text: delta ? (previous?.text ?? '') + text : text, done: !delta });
        if (delta && text) return { delta: text };
        break;
      }
      case 'response.output_item.done': {
        const item = outputItem.parse(frame.item);
        this.nonText ||= nonTextItem(item);
        if (item?.status === 'completed' && !item.content?.length) break;
        const message = this.message(index.parse(frame.output_index));
        message.final = messageText(item);
        message.parts.clear();
        break;
      }
      case 'response.completed':
        return this.finish(frame.response, requested);
    }
  }

  finish(value: unknown, requested: string) {
    const result = completed.parse(value);
    if (this.created?.id && result.id && result.id !== this.created.id)
      throw new PlanRequestError('incomplete', 'mismatch');
    if (!result.output && !result.status && !result.id && !this.messages.size)
      throw new PlanRequestError('incomplete', 'output');
    const output = result.output?.length
      ? result.output.map(messageText).join('')
      : ordered(this.messages, (message) => message.final ?? ordered(message.parts, (part) => part.text));
    const text = output.trim() ? output : null;
    const model = result.model ?? this.created?.model;
    const nonText = result.output?.length ? result.output.some(nonTextItem) : this.nonText;
    const completion: PlanCompletion = {
      outputKind: text ? 'text' : nonText ? 'non_text' : 'empty',
      usage: result.usage,
    };
    const answer = model ? { model, text } : { model: requested, modelSource: 'requested' as const, text };
    return { answer, completion };
  }
}

function parseEvent(payload: string, name: string) {
  const parsed = event.safeParse(JSON.parse(payload));
  if (!parsed.success) throw new PlanRequestError('incomplete', 'event');
  const frame = parsed.data;
  const named = name && name !== 'message' ? name : undefined;
  if (named && frame.type && named !== frame.type) throw new PlanRequestError('incomplete', 'mismatch');
  const type = frame.type ?? named;
  if (frame.error != null) throw new ProviderFailure(frame);
  if (!type) throw new PlanRequestError('incomplete', 'event');
  return { ...frame, type };
}

async function readAnswer(response: Response, requested: string, onDelta?: OnDelta) {
  const mediaType = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
  const source = chunks(response, answerBytes);
  const waitForEnd = !!onDelta || response.headers.get('x-trogonai-upstream') === '1';
  if (
    mediaType === 'application/json' ||
    (mediaType && /^application\/[a-z0-9][a-z0-9!#$&^_.+-]*\+json$/.test(mediaType))
  )
    return readDocument(source, requested);
  if (mediaType === 'text/event-stream') return readEvents(source, requested, waitForEnd, onDelta);
  if (mediaType && mediaType !== 'text/plain' && mediaType !== 'application/octet-stream') {
    void response.body?.cancel().catch(() => {});
    throw new PlanRequestError('incomplete', mediaType === 'text/html' ? 'media-type' : 'unsupported-type');
  }

  // Generic headers supply no framing. Inspect the first nonblank chunk
  // and keep the same byte budget and reader through completion.
  const reason = mediaType ? 'media-type' : 'missing-type';
  for await (const chunk of source) {
    const first = chunk.trimStart();
    if (!first) continue;
    async function* body() {
      yield first;
      yield* source;
    }
    if (first.startsWith('{')) return await readDocument(body(), requested);
    return await readEvents(body(), requested, waitForEnd, onDelta, reason);
  }
  throw new PlanRequestError('incomplete', reason);
}

async function readDocument(source: AsyncIterable<string>, requested: string) {
  let body = '';
  for await (const chunk of source) body += chunk;
  const result = document.parse(JSON.parse(body));
  if (result.error != null || result.status === 'failed') throw new ProviderFailure(result);
  if (result.status === 'incomplete') throw new ProviderFailure(result, partialResponse.parse(result));
  const limit = planLimit(result);
  if (limit) throw new PlanRequestError(limit);
  if (result.status !== 'completed' || (result.object === undefined && !Array.isArray(result.output)))
    throw new PlanRequestError('incomplete', 'output');
  return new AnswerStream().finish(result, requested);
}

async function readEvents(
  source: AsyncIterable<string>,
  requested: string,
  waitForEnd: boolean,
  onDelta?: OnDelta,
  untyped?: 'media-type' | 'missing-type',
) {
  const stream = new AnswerStream();
  let completed: ReturnType<AnswerStream['finish']> | undefined;
  let failure: ProviderFailure | undefined;
  let name = '';
  let data: string[] = [];
  for await (const line of lines(source)) {
    // The relay confirms its journal write at clean EOF. A terminal event
    // alone cannot distinguish a successful transfer from a dropped stream.
    // A provider refusal also ends the response. Drain the bounded gateway
    // body so the relay can settle without a spurious client cancellation.
    if (completed || failure) continue;
    if (line !== '') {
      if (untyped && !/^(?:event|data|id|retry)?:/.test(line)) throw new PlanRequestError('incomplete', untyped);
      if (line.startsWith('event:')) name = line.slice(6).trim();
      if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''));
      continue;
    }
    if (data.length) {
      const payload = data.join('\n');
      if (payload === '[DONE]') break;
      let update;
      try {
        update = stream.accept(parseEvent(payload, name), requested);
      } catch (error) {
        if (!waitForEnd || !(error instanceof ProviderFailure)) throw error;
        failure = error;
        continue;
      }
      if (update && 'delta' in update) {
        if (onDelta) await onDelta(update.delta);
      } else if (update) {
        if (!waitForEnd) return update;
        completed = update;
      }
    }
    data = [];
    name = '';
  }
  if (failure) throw failure;
  if (completed) return completed;
  throw new PlanRequestError('incomplete', 'truncated');
}

export async function planTurn(
  send: Request,
  model: string,
  signal: AbortSignal,
  onCompletion?: (completion: PlanCompletion) => void,
  onDelta?: OnDelta,
): Promise<{ model: string; text: string | null; modelSource?: 'requested' }> {
  let response;
  try {
    response = await request(send);
  } catch (error) {
    if (error instanceof PlanRequestError) throw error;
    if (signal.aborted) throw PlanTransferError.aborted(signal);
    throw new PlanRequestError('unavailable');
  }
  let result;
  try {
    result = await readAnswer(response, model, onDelta);
  } catch (error) {
    if (signal.aborted) throw PlanTransferError.aborted(signal, response.status);
    if (error instanceof PlanTransferError) throw error;
    if (error instanceof PlanRequestError)
      throw new PlanRequestError(
        error.kind === 'invalid' ? 'incomplete' : error.kind,
        error.reason,
        response.status,
        error.partial,
      );
    const reason = error instanceof SyntaxError ? 'json' : error instanceof z.ZodError ? 'output' : 'truncated';
    throw new PlanRequestError('incomplete', reason, response.status);
  }
  onCompletion?.(result.completion);
  return result.answer;
}
