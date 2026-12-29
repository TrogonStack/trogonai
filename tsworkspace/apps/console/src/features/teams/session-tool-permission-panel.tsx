import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { KeyRoundIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import {
  sessionToolPermissionClient,
  sessionToolPermissionDecisions,
  type SessionToolPermissionClient,
  type SessionToolPermissionDecision,
  type SessionToolPermissionView,
} from './session-tool-permission-client';
import {
  formatSessionToolPermissionExpiry,
  formatSha256Digest,
  sessionToolPermissionDecisionLabels,
  sessionToolPermissionExpired,
  sessionToolPermissionFailure,
  sessionToolPermissionQuestion,
  sessionToolPermissionStateLabels,
  useSessionToolPermissionExpired,
} from './session-tool-permission-display';
import { useTeamMutation } from './use-team-mutation';

const idPattern = /^[A-Za-z0-9_-]{1,128}$/;

function permissionKey(tag: string, projectId: string, teamId: string, handoffId: string, operationId: string) {
  return ['team-session-tool-permission', tag, projectId, teamId, handoffId, operationId] as const;
}

function validId(value: string) {
  return idPattern.test(value);
}

type PanelProps = {
  project: string;
  teamId: string;
  tag: string;
  onUnauthenticated: () => void;
  client?: SessionToolPermissionClient;
};

export function SessionToolPermissionPanel(props: PanelProps) {
  return <SessionToolPermissionPanelView key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function SessionToolPermissionPanelView({ project, teamId, tag, onUnauthenticated, client }: PanelProps) {
  const queries = useQueryClient();
  const transport = useMemo(() => client ?? sessionToolPermissionClient(tag), [client, tag]);
  const [handoffId, setHandoffId] = useState('');
  const [operationId, setOperationId] = useState('');
  const [loaded, setLoaded] = useState(false);
  const [signedOut, setSignedOut] = useState(false);
  const canLoad = validId(handoffId) && validId(operationId);

  useEffect(() => {
    return () => {
      void queries.cancelQueries({ queryKey: ['team-session-tool-permission', tag, project, teamId] });
      queries.removeQueries({ queryKey: ['team-session-tool-permission', tag, project, teamId] });
    };
  }, [queries, tag, project, teamId]);

  if (signedOut) return null;

  function unload() {
    setLoaded(false);
    void queries.cancelQueries({ queryKey: ['team-session-tool-permission', tag, project, teamId] });
    queries.removeQueries({ queryKey: ['team-session-tool-permission', tag, project, teamId] });
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <KeyRoundIcon aria-hidden className="text-primary-ink size-4" />
          Tool permission
        </CardTitle>
      </CardHeader>
      <div className="grid gap-4 p-4">
        <p className="text-muted-foreground text-sm">
          Enter the exact handoff ID and operation ID for one pending tool call. Approving once does not grant ongoing
          tool access, and this panel never changes delivery or review.
        </p>
        <div className="flex flex-wrap items-end gap-3">
          <Label className="grid min-w-[12rem] flex-1 gap-2 text-sm">
            Handoff ID
            <Input
              aria-label="Handoff ID"
              value={handoffId}
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
              onChange={(event) => {
                unload();
                setHandoffId(event.target.value.trim());
              }}
            />
          </Label>
          <Label className="grid min-w-[12rem] flex-1 gap-2 text-sm">
            Operation ID
            <Input
              aria-label="Operation ID"
              value={operationId}
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
              onChange={(event) => {
                unload();
                setOperationId(event.target.value.trim());
              }}
            />
          </Label>
          <Button type="button" disabled={!canLoad || loaded} onClick={() => setLoaded(true)}>
            Load tool permission
          </Button>
        </div>
        {loaded && canLoad && (
          <SessionToolPermissionReader
            key={JSON.stringify([tag, project, teamId, handoffId, operationId])}
            tag={tag}
            projectId={project}
            teamId={teamId}
            handoffId={handoffId}
            operationId={operationId}
            client={transport}
            onUnauthenticated={() => {
              unload();
              setSignedOut(true);
              onUnauthenticated();
            }}
          />
        )}
      </div>
    </Card>
  );
}

type ReaderProps = {
  tag: string;
  projectId: string;
  teamId: string;
  handoffId: string;
  operationId: string;
  client: SessionToolPermissionClient;
  onUnauthenticated: () => void;
};

function SessionToolPermissionReader({
  tag,
  projectId,
  teamId,
  handoffId,
  operationId,
  client,
  onUnauthenticated,
}: ReaderProps) {
  const queries = useQueryClient();
  const key = useMemo(
    () => permissionKey(tag, projectId, teamId, handoffId, operationId),
    [tag, projectId, teamId, handoffId, operationId],
  );
  const [reviewing, setReviewing] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  const [loadGeneration, setLoadGeneration] = useState(0);
  const scope = useMemo(
    () => ({ projectId, teamId, handoffId, operationId }),
    [projectId, teamId, handoffId, operationId],
  );

  const decide = useTeamMutation({
    // Pin the decision to the exact request displayed when the operator clicked.
    mutationFn: (input: Parameters<SessionToolPermissionClient['decideSessionToolPermission']>[0]) => {
      setSubmitted(true);
      return client.decideSessionToolPermission(input);
    },
    onMutate: () => queries.cancelQueries({ queryKey: key }),
    onSuccess: () => {
      setSubmitted(false);
      // Never keep a mutation result as the only view of the request; read again.
      decide.reset();
      setReviewing(true);
      setLoadGeneration((generation) => generation + 1);
    },
  });

  const query = useQuery({
    queryKey: [...key, loadGeneration],
    queryFn: ({ signal }) => client.getSessionToolPermission({ ...scope, signal }),
    retry: false,
    gcTime: 0,
    staleTime: 0,
    networkMode: 'always',
    refetchOnMount: 'always',
    enabled: !decide.isPending && !decide.isError,
    refetchOnWindowFocus: (current) => !current.state.error,
    refetchInterval: (current) => {
      const { data, error } = current.state;
      if (
        error ||
        (data?.state !== 'pending' && data?.state !== 'approved') ||
        data.handoffId !== handoffId ||
        data.operationId !== operationId
      )
        return false;
      return sessionToolPermissionExpired(data.expiresAtMs, Date.now()) ? false : 5_000;
    },
    refetchIntervalInBackground: false,
  });

  useEffect(() => {
    return () => {
      void queries.cancelQueries({ queryKey: key });
      queries.removeQueries({ queryKey: key });
    };
  }, [queries, key]);

  useEffect(() => {
    if (!reviewing) return;
    if (query.isFetching || query.isPending) return;
    setReviewing(false);
  }, [reviewing, query.isFetching, query.isPending, loadGeneration]);

  const queryCode = query.error && ConnectError.from(query.error).code;
  const decideCode = decide.error && ConnectError.from(decide.error).code;

  useEffect(() => {
    if (queryCode === Code.Unauthenticated || decideCode === Code.Unauthenticated) onUnauthenticated();
  }, [queryCode, decideCode, onUnauthenticated]);

  const mismatch = !!query.data && (query.data.handoffId !== handoffId || query.data.operationId !== operationId);
  const expired = useSessionToolPermissionExpired(query.data?.expiresAtMs);
  const signedOut = queryCode === Code.Unauthenticated || decideCode === Code.Unauthenticated;
  const expiredLiveRequest = expired && (query.data?.state === 'pending' || query.data?.state === 'approved');
  const hide = signedOut || reviewing || mismatch || !!queryCode || query.isPending || expiredLiveRequest;
  const snapshot = hide ? undefined : query.data;
  const loading = !signedOut && (query.isPending || reviewing);
  const busy = loading || decide.isPending;
  const canDecide = !!snapshot && snapshot.state === 'pending' && !expired && !busy;

  const refresh = () => {
    if (busy) return;
    setSubmitted(false);
    decide.reset();
    setReviewing(true);
    setLoadGeneration((generation) => generation + 1);
  };

  const alertCode = mismatch
    ? Code.DataLoss
    : decideCode && decideCode !== Code.Unauthenticated
      ? decideCode
      : queryCode && queryCode !== Code.Unauthenticated
        ? queryCode
        : undefined;

  if (signedOut) return null;

  return (
    <section
      aria-label="Current tool permission"
      aria-live="polite"
      className="bg-muted/40 grid gap-3 rounded-md border p-3"
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm font-medium">Current request</span>
        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{handoffId}</bdi>
        <span className="text-muted-foreground text-xs">·</span>
        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{operationId}</bdi>
        <Button type="button" size="sm" variant="outline" className="ml-auto" disabled={busy} onClick={refresh}>
          <RefreshCwIcon aria-hidden /> Refresh request
        </Button>
      </div>
      {loading ? (
        <p role="status" className="text-sm">
          Loading tool permission…
        </p>
      ) : alertCode ? (
        <p role="alert" className="text-danger-ink text-sm">
          {submitted && decideCode && decideCode !== Code.Aborted && decideCode !== Code.FailedPrecondition
            ? 'The host may have recorded your decision. Refresh the request to check its status before deciding again.'
            : sessionToolPermissionFailure(alertCode)}
        </p>
      ) : expiredLiveRequest ? (
        <p role="status" className="text-danger-ink text-sm">
          This tool permission request expired. Refresh to confirm it closed.
        </p>
      ) : snapshot ? (
        <RequestBody
          key={snapshot.requestId}
          snapshot={snapshot}
          canDecide={canDecide}
          busy={busy}
          onDecide={(decision) => {
            if (!canDecide || decide.isPending) return;
            // The browser can defer the expiry timer while this tab is inactive.
            if (sessionToolPermissionExpired(snapshot.expiresAtMs, Date.now())) {
              refresh();
              return;
            }
            decide.mutate({
              ...scope,
              requestId: snapshot.requestId,
              expectedRevision: snapshot.revision,
              decision,
            });
          }}
        />
      ) : null}
    </section>
  );
}

function RequestBody({
  snapshot,
  canDecide,
  busy,
  onDecide,
}: {
  snapshot: SessionToolPermissionView;
  canDecide: boolean;
  busy: boolean;
  onDecide: (decision: SessionToolPermissionDecision) => void;
}) {
  return (
    <div className="grid gap-3">
      <dl className="grid gap-3 sm:grid-cols-2">
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">Request ID</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{snapshot.requestId}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">Revision</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{snapshot.revision.toString()}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">State</dt>
          <dd>
            <Badge variant="secondary">{sessionToolPermissionStateLabels[snapshot.state]}</Badge>
          </dd>
        </div>
        <div className="flex flex-col gap-1">
          <dt className="micro text-muted-foreground">Expires</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{formatSessionToolPermissionExpiry(snapshot.expiresAtMs)}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1 sm:col-span-2">
          <dt className="micro text-muted-foreground">Trusted operation</dt>
          <dd className="font-mono text-sm wrap-anywhere">
            <bdi>{snapshot.operationName}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1 sm:col-span-2">
          <dt className="micro text-muted-foreground">Operation SHA-256</dt>
          <dd className="font-mono text-xs wrap-anywhere">
            <bdi>{formatSha256Digest(snapshot.operationSha256)}</bdi>
          </dd>
        </div>
        <div className="flex flex-col gap-1 sm:col-span-2">
          <dt className="micro text-muted-foreground">Arguments SHA-256</dt>
          <dd className="font-mono text-xs wrap-anywhere">
            <bdi>{formatSha256Digest(snapshot.argumentsSha256)}</bdi>
          </dd>
        </div>
        {snapshot.decision ? (
          <div className="flex flex-col gap-1 sm:col-span-2">
            <dt className="micro text-muted-foreground">Recorded decision</dt>
            <dd>
              <Badge variant="outline">{sessionToolPermissionDecisionLabels[snapshot.decision]}</Badge>
            </dd>
          </div>
        ) : null}
      </dl>
      {snapshot.state === 'pending' ? (
        <div className="grid gap-3 rounded-md border border-dashed p-3">
          <p className="text-sm font-medium">{sessionToolPermissionQuestion}</p>
          <p className="text-muted-foreground text-sm">
            Check both digests against the executor’s record. If you cannot verify the operation and its arguments,
            choose Deny.
          </p>
          <div role="group" aria-label={sessionToolPermissionQuestion} className="flex flex-wrap gap-2">
            {sessionToolPermissionDecisions.map((decision) => (
              <Button
                key={decision}
                type="button"
                variant={decision === 'deny' ? 'outline' : 'default'}
                disabled={!canDecide}
                aria-busy={busy}
                onClick={() => onDecide(decision)}
              >
                {sessionToolPermissionDecisionLabels[decision]}
              </Button>
            ))}
          </div>
        </div>
      ) : snapshot.state === 'approved' && snapshot.decision === 'approve_once' ? (
        <p role="status" className="text-sm">
          Approved once. Host consumption is still required before the tool can run.
        </p>
      ) : snapshot.state === 'denied' && snapshot.decision === 'deny' ? (
        <p role="status" className="text-sm">
          Denied. No tool grant was issued.
        </p>
      ) : (
        <p role="status" className="text-sm">
          This request is {sessionToolPermissionStateLabels[snapshot.state].toLowerCase()} and cannot be decided.
        </p>
      )}
    </div>
  );
}
