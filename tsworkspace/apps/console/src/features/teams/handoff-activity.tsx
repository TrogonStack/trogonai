import { Code, ConnectError } from '@connectrpc/connect';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ArrowRightLeftIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Textarea } from '@/components/ui/textarea';

import { activityClient, type HandoffAction, type HandoffEntry } from './activity-client';

const labels = {
  pause: 'Pause',
  resume: 'Resume',
  cancel: 'Cancel',
} as const;

function actionsFor(status: string): HandoffAction[] {
  switch (status) {
    case 'accepted':
    case 'queued':
      return ['pause', 'cancel'];
    case 'paused':
      return ['resume', 'cancel'];
    default:
      return [];
  }
}

function failure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this handoff activity.';
    case Code.NotFound:
      return 'No handoff activity found for this team.';
    case Code.InvalidArgument:
      return 'Check the project and team IDs.';
    case Code.FailedPrecondition:
      return 'This handoff changed. Refresh and try again.';
    case Code.Aborted:
      return 'This handoff changed. Refresh and try again.';
    case Code.DataLoss:
      return 'The activity response could not be verified.';
    default:
      return 'Handoff activity is unavailable. Try again.';
  }
}

function Controls({
  entry,
  canControl,
  project,
  teamId,
  tag,
  onUnauthenticated,
}: {
  onUnauthenticated: () => void;
  entry: HandoffEntry;
  canControl: boolean;
  project: string;
  teamId: string;
  tag: string;
}) {
  const queries = useQueryClient();
  const client = useMemo(() => activityClient(tag), [tag]);
  const [pending, setPending] = useState<{ action: HandoffAction; requestId: string }>();
  const [reason, setReason] = useState('');
  const control = useMutation({
    mutationFn: async ({ action, requestId, reason }: { action: HandoffAction; requestId: string; reason: string }) =>
      client.controlHandoff({
        project,
        teamId,
        handoffId: entry.handoffId,
        expectedRevision: entry.revision,
        action,
        reason,
        requestId,
      }),
    onError: (error) => {
      const code = ConnectError.from(error).code;
      if (code === Code.Unauthenticated) {
        queries.removeQueries({ queryKey: ['handoff-activity', tag, project, teamId] });
        onUnauthenticated();
      } else if (code === Code.PermissionDenied) {
        setPending(undefined);
        void queries.resetQueries({ queryKey: ['handoff-activity', tag, project, teamId] });
      }
    },
    onSuccess: () => {
      setPending(undefined);
      setReason('');
      void queries.invalidateQueries({ queryKey: ['handoff-activity', tag, project, teamId] });
    },
  });
  const options = canControl ? actionsFor(entry.status) : [];
  if (!options.length) return null;
  return (
    <div className="flex flex-wrap gap-2">
      {options.map((action) => (
        <Button
          key={action}
          size="sm"
          variant={action === 'cancel' ? 'destructive' : 'outline'}
          onClick={() => {
            control.reset();
            setReason('');
            setPending({ action, requestId: crypto.randomUUID() });
          }}
        >
          {labels[action]}
        </Button>
      ))}
      {pending && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !control.isPending) setPending(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!control.isPending}>
            <DialogHeader>
              <DialogTitle>{labels[pending.action]} handoff?</DialogTitle>
              <DialogDescription className="font-mono text-xs wrap-anywhere">
                {entry.handoffId} · revision {entry.revision.toString()}
              </DialogDescription>
            </DialogHeader>
            <div className="grid min-w-0 gap-3 wrap-anywhere">
              <p>
                {entry.senderAgentId} → {entry.recipientAgentId}
              </p>
              <label className="grid gap-2 text-sm">
                Reason
                <Textarea
                  value={reason}
                  onChange={(event) => setReason(event.target.value)}
                  disabled={control.isPending || !!control.error}
                  required
                />
              </label>
              {control.error && (
                <p role="alert" className="text-danger-ink">
                  {failure(ConnectError.from(control.error).code)}
                </p>
              )}
            </div>
            <DialogFooter>
              <Button variant="ghost" disabled={control.isPending} onClick={() => setPending(undefined)}>
                Back
              </Button>
              <Button
                variant={pending.action === 'cancel' ? 'danger' : 'default'}
                disabled={control.isPending || !reason.trim()}
                onClick={() =>
                  control.mutate({
                    action: pending.action,
                    requestId: pending.requestId,
                    reason: reason.trim(),
                  })
                }
              >
                {control.isPending ? 'Submitting…' : 'Confirm ' + labels[pending.action].toLowerCase()}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}

function when(ms: bigint) {
  const date = new Date(Number(ms));
  return Number.isFinite(date.getTime()) ? date.toISOString() : ms.toString();
}

export function HandoffActivityPanel({
  project,
  teamId,
  tag,
  onUnauthenticated,
}: {
  project: string;
  teamId: string;
  tag: string;
  onUnauthenticated: () => void;
}) {
  const client = useMemo(() => activityClient(tag), [tag]);
  const [expired, setExpired] = useState(false);
  const query = useQuery({
    queryKey: ['handoff-activity', tag, project, teamId],
    queryFn: ({ signal }) => client.getActivity(project, teamId, signal),
    retry: false,
    enabled: !expired,
    gcTime: 0,
    networkMode: 'always',
  });
  const error = query.error && ConnectError.from(query.error).code;
  useEffect(() => {
    if (error === Code.Unauthenticated) onUnauthenticated();
  }, [error, onUnauthenticated]);
  if (expired || error === Code.Unauthenticated) return null;
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <ArrowRightLeftIcon aria-hidden className="text-primary-ink size-4" /> Handoff activity
          {!query.isFetching && !error && query.data && <Badge variant="secondary">{query.data.entries.length}</Badge>}
        </CardTitle>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
        >
          <RefreshCwIcon aria-hidden /> Refresh activity
        </Button>
      </CardHeader>
      <div aria-live="polite">
        {query.isFetching ? (
          <p role="status" className="p-4">
            Loading handoff activity…
          </p>
        ) : error ? (
          <p role="alert" className="text-danger-ink p-4">
            {failure(error)}
          </p>
        ) : query.data?.entries.length ? (
          <ul className="divide-y" aria-label="Handoff activity">
            {query.data.entries.map((item) => (
              <li key={item.handoffId} className="grid gap-3 px-4 py-3">
                <div className="flex flex-wrap items-center gap-2">
                  <Badge variant="secondary">{item.status}</Badge>
                  <bdi className="font-mono text-xs wrap-anywhere">{item.handoffId}</bdi>
                  <span className="text-muted-foreground font-mono text-xs">Revision {item.revision.toString()}</span>
                </div>
                <p className="font-mono text-sm wrap-anywhere whitespace-pre-wrap">
                  <bdi>{item.senderAgentId}</bdi>
                  {' → '}
                  <bdi>{item.recipientAgentId}</bdi>
                </p>
                {item.replyTo && (
                  <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                    Reply to <bdi>{item.replyTo}</bdi>
                  </p>
                )}
                <time dateTime={when(item.timestampMs)} className="text-muted-foreground text-xs">
                  {when(item.timestampMs)}
                </time>
                <Controls
                  key={item.revision.toString()}
                  entry={item}
                  canControl={query.data.canControl}
                  project={project}
                  teamId={teamId}
                  tag={tag}
                  onUnauthenticated={() => {
                    setExpired(true);
                    onUnauthenticated();
                  }}
                />
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-muted-foreground p-6 text-center text-sm">No handoff activity for this team.</p>
        )}
      </div>
    </Card>
  );
}
