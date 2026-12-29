import { Code, ConnectError } from '@connectrpc/connect';
import { useMutation } from '@tanstack/react-query';
import { UserPlusIcon, UsersRoundIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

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
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import { Members } from './members';
import { membershipClient, type MembershipClient } from './membership-client';
import type { Roster } from './roster-client';

// Match TeamState::LAST_ADDITION_REVISION. Every edit consumes one revision.
const LAST_ADDITION_REVISION = 16_385n;
const ADD_CAPACITY_LOW_MAX = 32n;

type Pending =
  | { kind: 'create' }
  | { kind: 'add'; agentId: string; expectedRevision: bigint }
  | { kind: 'remove'; agentId: string; expectedRevision: bigint };

type PanelProps = {
  tag: string;
  project: string;
  teamId: string;
  roster: Roster | undefined;
  onChanged: () => void | Promise<void>;
  onUnauthenticated: () => void;
  client?: MembershipClient;
};

function failure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to change this team.';
    case Code.NotFound:
      return 'No team found. Create it or check the project and team IDs.';
    case Code.AlreadyExists:
      return 'That team already exists. Refresh the roster before trying again.';
    case Code.InvalidArgument:
      return 'Check the Agent ID and try again.';
    case Code.ResourceExhausted:
      return 'The service has no capacity for this change. Check the current roster and storage limits.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'Team membership changed. Review the current roster before trying again.';
    case Code.DataLoss:
      return 'The membership response could not be verified.';
    case Code.Unavailable:
    case Code.DeadlineExceeded:
    case Code.Unknown:
      return 'The membership change is uncertain. Refresh the roster before trying again.';
    default:
      return 'Team membership is unavailable. Try again.';
  }
}

function opaqueAgentId(value: string) {
  return !!value && value.trim() === value;
}

export function MembershipPanel(props: PanelProps) {
  return <MembershipView key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function MembershipView({ tag, project, teamId, roster, onChanged, onUnauthenticated, client }: PanelProps) {
  const transport = useMemo(() => client ?? membershipClient(tag), [client, tag]);
  const [agentDraft, setAgentDraft] = useState('');
  const [pending, setPending] = useState<Pending>();
  const [denied, setDenied] = useState(false);
  const [expired, setExpired] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [stale, setStale] = useState(false);
  const [notice, setNotice] = useState<Code>();

  useEffect(() => {
    if (!pending) return;
    if (pending.kind === 'create') {
      if (roster) {
        setPending(undefined);
        setStale(true);
        setNotice(Code.Aborted);
      }
      return;
    }
    if (!roster || roster.revision !== pending.expectedRevision) {
      setPending(undefined);
      setAgentDraft('');
      setStale(true);
      setNotice(Code.Aborted);
    }
  }, [roster, pending]);

  const command = useMutation({
    retry: false,
    networkMode: 'always',
    mutationFn: async (action: Pending) => {
      if (action.kind === 'create') {
        return transport.createTeam({ project, teamId });
      }
      if (!roster || roster.revision !== action.expectedRevision) {
        throw new ConnectError('Team membership changed.', Code.Aborted);
      }
      if (action.kind === 'add') {
        return transport.addMember({
          project,
          teamId,
          tenant: roster.tenant,
          agentId: action.agentId,
          expectedRevision: action.expectedRevision,
          expectedMembers: roster.members,
        });
      }
      return transport.removeMember({
        project,
        teamId,
        tenant: roster.tenant,
        agentId: action.agentId,
        expectedRevision: action.expectedRevision,
        expectedMembers: roster.members,
      });
    },
  });

  const busy = command.isPending || refreshing;
  const refresh = async () => {
    setRefreshing(true);
    try {
      await onChanged();
    } finally {
      setRefreshing(false);
    }
  };

  const refuse = (code: Code) => {
    if (code === Code.Unauthenticated) {
      setExpired(true);
      setPending(undefined);
      onUnauthenticated();
      return;
    }
    if (code === Code.PermissionDenied) {
      setDenied(true);
      setPending(undefined);
    }
  };

  const confirm = () => {
    if (!pending || busy || denied || expired) return;
    if (pending.kind !== 'create') {
      if (!roster || roster.revision !== pending.expectedRevision) {
        setPending(undefined);
        setStale(true);
        setNotice(Code.Aborted);
        return;
      }
    } else if (roster) {
      setPending(undefined);
      setAgentDraft('');
      setStale(true);
      setNotice(Code.Aborted);
      return;
    }
    command.mutate(pending, {
      onSuccess: () => {
        setPending(undefined);
        setAgentDraft('');
        setStale(false);
        setNotice(undefined);
        command.reset();
        void refresh();
      },
      onError: (error) => {
        const code = ConnectError.from(error).code;
        setPending(undefined);
        if (code === Code.Unauthenticated || code === Code.PermissionDenied) {
          refuse(code);
          return;
        }
        setNotice(code);
        if (code === Code.Aborted || code === Code.FailedPrecondition || code === Code.AlreadyExists) {
          setStale(true);
          void refresh();
        } else if (
          code === Code.Unavailable ||
          code === Code.DeadlineExceeded ||
          code === Code.Unknown ||
          code === Code.ResourceExhausted ||
          code === Code.DataLoss
        ) {
          void refresh();
        }
      },
    });
  };

  if (expired) return null;

  const addSlots = roster && LAST_ADDITION_REVISION - roster.revision;
  const additionsExhausted = addSlots !== undefined && addSlots <= 0n;
  const additionsLow = addSlots !== undefined && addSlots >= 1n && addSlots <= ADD_CAPACITY_LOW_MAX;
  const canReviewAdd =
    !!roster &&
    !additionsExhausted &&
    opaqueAgentId(agentDraft) &&
    !roster.members.includes(agentDraft) &&
    !busy &&
    !denied;

  return (
    <>
      {roster && (
        <Members
          roster={roster}
          action={
            denied
              ? undefined
              : (id) => (
                  <Button
                    type="button"
                    size="sm"
                    variant="destructive"
                    disabled={busy}
                    onClick={() => {
                      command.reset();
                      setNotice(undefined);
                      setStale(false);
                      setPending({
                        kind: 'remove',
                        agentId: id,
                        expectedRevision: roster.revision,
                      });
                    }}
                  >
                    Review remove
                  </Button>
                )
          }
        />
      )}
      <Card>
        <CardHeader className="flex-wrap">
          <CardTitle className="flex items-center gap-2">
            <UsersRoundIcon aria-hidden className="text-primary-ink size-4" />
            Team membership
          </CardTitle>
        </CardHeader>
        <div aria-live="polite" className="grid gap-4 p-4">
          {denied ? (
            <p role="alert" className="text-danger-ink">
              {failure(Code.PermissionDenied)}
            </p>
          ) : (
            <>
              {notice && (
                <p role="alert" className="text-danger-ink text-sm">
                  {failure(notice)}
                </p>
              )}
              {stale && notice === Code.Aborted && (
                <p role="status" className="text-muted-foreground text-xs">
                  The previous draft was discarded because the roster changed.
                </p>
              )}

              {!roster ? (
                <div className="grid gap-3">
                  <p role="status">No team found for this project and team ID.</p>
                  <Button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      command.reset();
                      setNotice(undefined);
                      setStale(false);
                      setPending({ kind: 'create' });
                    }}
                  >
                    Review create team
                  </Button>
                </div>
              ) : (
                <>
                  {additionsLow ? (
                    <p role="status" className="text-muted-foreground text-sm">
                      {addSlots === 1n
                        ? 'You can add at most 1 more member.'
                        : `You can add at most ${addSlots} more members.`}{' '}
                      Each roster change counts toward this limit.
                    </p>
                  ) : null}
                  {additionsExhausted ? (
                    <p role="status" className="text-muted-foreground text-sm">
                      This team can only remove members. Removing someone does not reopen enrollment.
                    </p>
                  ) : null}
                  <div className="flex flex-wrap items-end gap-3">
                    <Label className="grid min-w-56 flex-1 gap-2">
                      Agent ID to add
                      <Input
                        value={agentDraft}
                        spellCheck={false}
                        autoComplete="off"
                        disabled={additionsExhausted || busy}
                        aria-invalid={
                          !!agentDraft && (!opaqueAgentId(agentDraft) || roster.members.includes(agentDraft))
                        }
                        onChange={(event) => {
                          setAgentDraft(event.target.value);
                          setNotice(undefined);
                          setStale(false);
                        }}
                      />
                    </Label>
                    <Button
                      type="button"
                      disabled={!canReviewAdd}
                      onClick={() => {
                        if (!canReviewAdd || !roster) return;
                        command.reset();
                        setNotice(undefined);
                        setStale(false);
                        setPending({
                          kind: 'add',
                          agentId: agentDraft,
                          expectedRevision: roster.revision,
                        });
                      }}
                    >
                      <UserPlusIcon aria-hidden /> Review add
                    </Button>
                  </div>
                </>
              )}
            </>
          )}
        </div>

        {pending && !denied && !expired && (
          <Dialog
            open
            onOpenChange={(open) => {
              if (!open && !busy) setPending(undefined);
            }}
          >
            <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!busy}>
              <DialogHeader>
                <DialogTitle>
                  {pending.kind === 'create'
                    ? 'Create team?'
                    : pending.kind === 'add'
                      ? 'Add member?'
                      : 'Remove member?'}
                </DialogTitle>
                <DialogDescription className="font-mono text-xs wrap-anywhere">
                  {project} / {teamId}
                  {pending.kind !== 'create' ? ` · Revision ${pending.expectedRevision.toString()}` : ''}
                </DialogDescription>
              </DialogHeader>
              <div className="grid gap-3 text-sm">
                {pending.kind === 'create' ? (
                  <p>Create an empty team at revision 1. Membership edits use that revision afterward.</p>
                ) : pending.kind === 'add' ? (
                  <p>
                    Add <bdi className="font-mono text-xs">{pending.agentId}</bdi> at the observed revision. A
                    conflicting change must be reviewed from a fresh roster.
                  </p>
                ) : (
                  <p>
                    Remove <bdi className="font-mono text-xs">{pending.agentId}</bdi> at the observed revision. Removal
                    revokes Team access. If the Agent rejoins, this request cannot remove it again.
                  </p>
                )}
              </div>
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    if (!busy) setPending(undefined);
                  }}
                >
                  Cancel
                </Button>
                <Button
                  type="button"
                  variant={pending.kind === 'remove' ? 'destructive' : 'default'}
                  disabled={busy}
                  onClick={confirm}
                >
                  {busy
                    ? 'Applying…'
                    : pending.kind === 'create'
                      ? 'Confirm create'
                      : pending.kind === 'add'
                        ? 'Confirm add'
                        : 'Confirm remove'}
                </Button>
              </DialogFooter>
            </DialogContent>
          </Dialog>
        )}
      </Card>
    </>
  );
}
