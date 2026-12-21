import { CopyButton } from '@/components/copy-button';

import type { WorkerPage } from '../../worker-access';

const outcomes = {
  completed: 'Completed',
  incomplete: 'Incomplete response',
  quota: 'Quota exhausted',
  usage_limit: 'Usage limit reached',
  rate_limited: 'Rate limited',
  unauthorized: 'Authorization failed',
  payment_required: 'Payment required',
  provider_error: 'Provider error',
  cancelled: 'Cancelled',
  interrupted: 'Interrupted',
  rejected: 'Rejected',
  invalid: 'Invalid request',
  duplicate: 'Duplicate request',
  unavailable: 'Unavailable',
  denied: 'Access denied',
};

export function WorkerActivityList({ activity }: Pick<WorkerPage, 'activity'>) {
  return (
    <section aria-label="Recent authorization decisions" className="flex min-w-0 flex-col gap-1 text-xs">
      <h4 className="font-medium">Recent authorization decisions</h4>
      {activity === null ? (
        <p className="text-muted-foreground">Worker activity is temporarily unavailable.</p>
      ) : activity.length === 0 ? (
        <p className="text-muted-foreground">No recent worker requests for this account.</p>
      ) : (
        <>
          <p className="text-muted-foreground">An allowed request can still fail at the provider.</p>
          <ol className="max-h-64 divide-y overflow-auto">
            {activity.map(
              ({ agent, decision, operation, occurredAt, trace, outcome, inputTokens, outputTokens }, index) => (
                <li key={trace ?? index} className="flex flex-col gap-1 py-2">
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                    <code>{agent}</code>
                    <span>{operation === 'responses' ? 'Send prompt' : 'List models'}</span>
                    <span className={decision === 'allow' ? 'text-success-ink' : 'text-danger-ink'}>
                      {decision === 'allow' ? 'Allowed' : 'Denied'}
                    </span>
                    {outcome && (
                      <span className={outcome === 'completed' ? undefined : 'text-danger-ink'}>
                        {outcomes[outcome]}
                      </span>
                    )}
                  </div>
                  <div className="text-muted-foreground flex flex-wrap items-center gap-x-3 gap-y-1 tabular-nums">
                    <time dateTime={occurredAt}>{new Date(occurredAt).toLocaleString()}</time>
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
                    {trace && (
                      <span className="flex items-center gap-1">
                        <code className="select-all">{trace}</code>
                        <CopyButton
                          label={`trace command for ${trace}`}
                          value={`mise run provider-demo:traces -- --json ${trace}`}
                        />
                      </span>
                    )}
                  </div>
                </li>
              ),
            )}
          </ol>
        </>
      )}
    </section>
  );
}
