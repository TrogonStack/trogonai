import type { PlanTrace, TraceReason } from './chatgpt-plan';

const outputLabels = {
  text: 'Text response',
  non_text: 'Non-text output',
  empty: 'Empty response',
};

const traceErrors = {
  quota: 'Insufficient credits or quota',
  'usage-limit': 'Plan usage limit reached',
  'rate-limit': 'Rate limited',
  'payment-required': 'Payment required',
  reconnect: 'Sign-in required',
  'auth-recovered': 'Access restored',
  'auth-unavailable': 'Access check unavailable',
  'auth-rejected': 'Access declined',
  rejected: 'Request declined',
  invalid: 'Invalid response',
  unavailable: 'Provider unavailable',
  incomplete: 'Incomplete response',
};

const authorizationErrors = {
  denied: 'Sign-in declined',
  expired: 'Connection expired',
  failed: 'Sign-in failed',
  scope: 'Plan access missing',
  unavailable: 'Sign-in unavailable',
  registration: 'Registration unavailable',
  mismatch: 'Account mismatch',
  busy: 'Sign-in in progress',
  workspace: 'Workspace access denied',
  timeout: 'Sign-in timed out',
  cancelled: 'Sign-in cancelled',
  changed: 'Registration changed',
};

type Props = {
  traces: PlanTrace[];
  reasons?: Record<TraceReason, string>;
};

function operationLabel(trace: PlanTrace) {
  if (trace.operation === 'authorization') return 'ChatGPT sign-in';
  return trace.operation === 'models' ? 'List models' : trace.model;
}

function outcomeLabel(trace: PlanTrace, reasons: Props['reasons']) {
  if (trace.operation === 'authorization') return authorizationErrors[trace.error];
  if (trace.error) return trace.reason && reasons ? reasons[trace.reason] : traceErrors[trace.error];
  if (trace.operation === 'responses' && trace.outputKind) return 'Succeeded · ' + outputLabels[trace.outputKind];
  return 'Succeeded';
}

function TokenUsage({ trace }: { trace: Extract<PlanTrace, { operation: 'responses' }> }) {
  const { inputTokens, outputTokens } = trace;
  if (inputTokens === undefined && outputTokens === undefined) return null;
  return (
    <div className="flex flex-wrap gap-x-3 gap-y-1 tabular-nums">
      {trace.error === 'incomplete' && <span>Partial usage</span>}
      {inputTokens !== undefined && (
        <span>
          {inputTokens.toLocaleString()} input {inputTokens === 1 ? 'token' : 'tokens'}
        </span>
      )}
      {outputTokens !== undefined && (
        <span>
          {outputTokens.toLocaleString()} output {outputTokens === 1 ? 'token' : 'tokens'}
        </span>
      )}
    </div>
  );
}

export function RequestTraces({ traces, reasons }: Props) {
  if (!traces.length) return null;
  return (
    <section aria-label="Request traces" className="flex min-w-0 flex-col gap-2">
      <h3 className="font-medium">Request traces</h3>
      <ol className="divide-y rounded-lg border px-3 text-xs">
        {traces.map((trace) => (
          <li key={trace.id} className="flex flex-col gap-1 py-2">
            <div className="flex flex-wrap items-center justify-between gap-1">
              <span className="font-medium break-all">{operationLabel(trace)}</span>
              <span className={trace.error ? 'text-danger-ink' : 'text-success-ink'}>
                {outcomeLabel(trace, reasons)}
              </span>
            </div>
            {trace.operation === 'responses' && <TokenUsage trace={trace} />}
            <div className="text-muted-foreground flex flex-wrap items-center gap-x-3 gap-y-1">
              <span>{new Date(trace.startedAt).toLocaleTimeString()}</span>
              <span>{trace.durationMs} ms</span>
              {trace.operation === 'responses' && trace.via === 'llm-gateway' && <span>LLM Gateway</span>}
              {trace.operation !== 'authorization' && trace.httpStatus && <span>HTTP {trace.httpStatus}</span>}
              <code className="break-all">{trace.id}</code>
            </div>
          </li>
        ))}
      </ol>
    </section>
  );
}
