import { Code, ConnectError } from '@connectrpc/connect';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

export function Failure({ error, retry }: { error: unknown; retry?: () => void }) {
  if (!error) return null;
  const fault = ConnectError.from(error);
  const conflict = fault.code === Code.Aborted || fault.code === Code.AlreadyExists;
  return (
    <div
      role="alert"
      className="bg-danger-soft text-danger-ink flex items-center justify-between gap-3 rounded-md p-3 text-sm wrap-anywhere"
    >
      {conflict
        ? 'This revision is out of date or the name is taken. Refresh before retrying.'
        : fault.rawMessage || 'The workflow service did not respond.'}
      {retry && (
        <Button variant="outline" onClick={retry}>
          Retry
        </Button>
      )}
    </div>
  );
}

export function Status({ value }: { value: string }) {
  const tone = ['published', 'completed', 'enabled'].includes(value)
    ? 'bg-success-soft text-success-ink'
    : ['failed', 'rejected'].includes(value)
      ? 'bg-danger-soft text-danger-ink'
      : ['approval', 'publication', 'waiting', 'paused'].includes(value)
        ? 'bg-warning-soft text-warning-ink'
        : 'bg-muted text-muted-foreground';
  return (
    <Badge variant="secondary" className={tone}>
      <span className="size-1.5 rounded-full bg-current" />
      {value}
    </Badge>
  );
}

export const codeStyle =
  'bg-muted/60 max-h-72 overflow-auto rounded-md p-3 font-mono text-xs leading-5 whitespace-pre-wrap wrap-anywhere';
