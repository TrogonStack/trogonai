import { ROOT_CONTEXT, SpanKind, SpanStatusCode, TraceFlags, type Tracer } from '@opentelemetry/api';
import { resourceFromAttributes } from '@opentelemetry/resources';
import { BatchSpanProcessor, TracerProvider, type SpanExporter } from '@opentelemetry/sdk-trace';

import type { PlanDeployment } from '../../plan-deployment.ts';
import { type PlanCompletion, PlanRequestError, PlanTransferError } from '../plan-responses.ts';

export function planTracerProvider(exporter?: SpanExporter, deployment?: PlanDeployment) {
  return new TracerProvider({
    resource: resourceFromAttributes({
      'service.name': 'trogonai-console',
      'service.namespace': 'trogonai',
      ...(deployment && {
        'deployment.environment.name': deployment.environment,
        'trogonai.organization.id': deployment.organization,
      }),
    }),
    spanProcessors: exporter ? [new BatchSpanProcessor({ exporter, scheduledDelayMillis: 1000 })] : [],
  });
}

type Request = { operation: 'models' } | { operation: 'responses'; model: string };
export type TraceParent = `00-${string}-${string}-${'00' | '01'}`;
type TraceContext = {
  traceparent: TraceParent;
  viaGateway(): void;
  completed(completion: PlanCompletion): void;
};
type PlanTrace = Request & {
  id: string;
  startedAt: number;
  durationMs: number;
  httpStatus?: number;
  via?: 'llm-gateway';
  error?: PlanRequestError['kind'];
  reason?: PlanRequestError['reason'];
  outputKind?: PlanCompletion['outputKind'];
  inputTokens?: number;
  outputTokens?: number;
};

function recordUsage(trace: PlanTrace, usage: PlanCompletion['usage']) {
  // The gateway's inference span owns provider usage. Keep the Console copy for display only.
  if (usage?.input_tokens !== undefined) trace.inputTokens = usage.input_tokens;
  if (usage?.output_tokens !== undefined) trace.outputTokens = usage.output_tokens;
}

function httpError(failure: PlanRequestError) {
  if (failure.httpStatus && failure.httpStatus >= 400) return String(failure.httpStatus);
  if (failure instanceof PlanTransferError) return failure.transport === 'cancelled' ? undefined : failure.transport;
  if (!failure.httpStatus) return failure.kind;
}

function streamFailure(failure: PlanRequestError, via: PlanTrace['via']) {
  if (failure instanceof PlanTransferError && failure.transport !== 'timeout') return failure.transport;
  switch (failure.kind) {
    case 'quota':
    case 'reconnect':
      return failure.kind;
    case 'usage-limit':
      return 'usage_limit';
    case 'rate-limit':
      return 'rate_limited';
    case 'payment-required':
      return 'payment_required';
    case 'auth-recovered':
    case 'auth-rejected':
    case 'auth-unavailable':
      return 'unauthorized';
    case 'unavailable':
      return via && failure.httpStatus ? 'provider_error' : 'unavailable';
    case 'rejected':
      return 'provider_error';
    case 'invalid':
    case 'incomplete':
      if (failure.reason === 'relay') return 'rejected';
      return failure.reason === 'provider' && !failure.partial ? 'provider_error' : 'incomplete';
  }
}

export function planTraces(tracer: Tracer) {
  const recent: PlanTrace[] = [];

  async function run<T>(request: Request, call: (context: TraceContext) => Promise<T>) {
    const startedAt = Date.now();
    const start = performance.now();
    const inference = request.operation === 'responses';
    const span = tracer.startSpan(
      'POST',
      {
        kind: SpanKind.CLIENT,
        attributes: {
          'http.request.method': 'POST',
          'url.scheme': 'http',
        },
      },
      ROOT_CONTEXT,
    );
    const { traceId, spanId, traceFlags } = span.spanContext();
    const trace: PlanTrace = { ...request, id: traceId, startedAt, durationMs: 0 };
    try {
      const value = await call({
        traceparent: `00-${traceId}-${spanId}-${traceFlags & TraceFlags.SAMPLED ? '01' : '00'}`,
        viaGateway() {
          trace.via = 'llm-gateway';
          span.setAttribute('trogonai.gateway', 'llm-gateway');
        },
        completed({ outputKind, usage }) {
          trace.outputKind = outputKind;
          span.setAttribute('trogonai.stream.output_kind', outputKind);
          recordUsage(trace, usage);
        },
      });
      if (inference) span.setAttribute('trogonai.stream.outcome', 'completed');
      trace.httpStatus = 200;
      return { trace, value } as const;
    } catch (error) {
      const failure = error instanceof PlanRequestError ? error : new PlanRequestError('unavailable');
      trace.error = failure.kind;
      trace.reason = failure.reason;
      trace.httpStatus = failure.httpStatus;
      // A provider error delivered in a complete HTTP 200 stream belongs to the inference span.
      const errorType = httpError(failure);
      if (errorType) {
        span.setStatus({ code: SpanStatusCode.ERROR });
        span.setAttribute('error.type', errorType);
      }
      if (inference) {
        span.setAttribute('trogonai.stream.outcome', streamFailure(failure, trace.via));
        recordUsage(trace, failure.partial?.usage);
      }
      if (failure.reason) span.setAttribute('trogonai.stream.failure_reason', failure.reason);
      return { trace, failure } as const;
    } finally {
      trace.durationMs = Math.round(performance.now() - start);
      if (trace.httpStatus) span.setAttribute('http.response.status_code', trace.httpStatus);
      span.end();
      recent.unshift(trace);
      if (recent.length > 10) recent.pop();
    }
  }

  return { recent, run };
}

export type AuthorizationFailure =
  | 'denied'
  | 'workspace'
  | 'timeout'
  | 'changed'
  | 'cancelled'
  | 'expired'
  | 'scope'
  | 'failed'
  | 'unavailable'
  | 'registration'
  | 'mismatch'
  | 'busy';

type AuthorizationTrace = {
  operation: 'authorization';
  id: string;
  startedAt: number;
  durationMs: number;
  error: AuthorizationFailure;
};

// A browser may never return from the provider. A missing callback supplies
// neither an HTTP status nor a provider explanation.
export function authorizationTraces(tracer: Tracer) {
  const recent: AuthorizationTrace[] = [];
  function failed(error: AuthorizationFailure, startedAt: number) {
    const end = Math.max(Date.now(), startedAt);
    const span = tracer.startSpan('authorize ChatGPT', { startTime: startedAt }, ROOT_CONTEXT);
    span.setStatus({ code: SpanStatusCode.ERROR });
    span.setAttribute('error.type', error);
    span.end(end);
    recent.unshift({
      operation: 'authorization',
      id: span.spanContext().traceId,
      startedAt,
      durationMs: end - startedAt,
      error,
    });
    if (recent.length > 10) recent.pop();
  }
  return { recent, failed };
}
