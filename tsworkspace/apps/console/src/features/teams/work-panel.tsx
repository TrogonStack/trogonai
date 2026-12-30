import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { BriefcaseIcon, ClipboardListIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { NativeSelect } from '@/components/field';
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
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import { eligiblePendingPrivateRequests, type HandoffEntry } from './activity-client';
import type { JobClient, JobPanelDef, JobPlan, JobSnapshot, JobStepDef } from './job-client';
import { dependencyLabel, PlanDependencyEdges, prerequisiteChoices, removePlanNode } from './job-plan-dependencies';
import { useTeamMutation } from './use-team-mutation';
import { WorkClaimLease } from './work-claim-lease';
import type { WorkClient, WorkSnapshot } from './work-client';

export const workRefresh = { intervalMs: 5_000 };

function workKey(project: string, teamId: string, taskId: string) {
  return ['team-work', project, teamId, taskId] as const;
}

function jobKey(project: string, teamId: string, jobId: string) {
  return ['team-job', project, teamId, jobId] as const;
}

function failure(code: Code, kind: 'work' | 'job') {
  switch (code) {
    case Code.PermissionDenied:
      return kind === 'work' ? 'You do not have access to this work.' : 'You do not have access to this job.';
    case Code.NotFound:
      return kind === 'work' ? 'No work found. Check the task ID.' : 'No job found. Check the job ID.';
    case Code.InvalidArgument:
      return kind === 'work' ? 'Check the work fields and try again.' : 'Check the job plan and try again.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return kind === 'work' ? 'This work changed. Refresh and try again.' : 'This job changed. Refresh and try again.';
    case Code.AlreadyExists:
      return kind === 'work' ? 'That work offer already exists.' : 'That job already exists.';
    case Code.DataLoss:
      return kind === 'work' ? 'The work response could not be verified.' : 'The job response could not be verified.';
    default:
      return kind === 'work' ? 'Work is unavailable. Try again.' : 'The job is unavailable. Try again.';
  }
}

function parseBudget(value: string): bigint | undefined {
  if (!value.trim()) return 0n;
  if (!/^\d+$/.test(value.trim())) return undefined;
  try {
    const budget = BigInt(value.trim());
    return budget <= 18446744073709551615n ? budget : undefined;
  } catch {
    return undefined;
  }
}

function Field({
  label,
  value,
  onChange,
  disabled,
  mono = true,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
  mono?: boolean;
}) {
  return (
    <Label className="grid min-w-[10rem] flex-1 gap-2 text-sm">
      {label}
      <Input
        value={value}
        onChange={(event) => onChange(event.target.value)}
        autoComplete="off"
        spellCheck={false}
        disabled={disabled}
        className={mono ? 'font-mono' : undefined}
      />
    </Label>
  );
}

export function TeamWorkPanel(props: {
  project: string;
  teamId: string;
  admin: boolean;
  work: WorkClient;
  jobs: JobClient;
  activityEntries?: readonly HandoffEntry[];
  inspection?: HandoffEntry;
  onCloseInspection?: () => void;
  onUnauthenticated: () => void;
}) {
  return <WorkPanelView key={JSON.stringify([props.project, props.teamId])} {...props} />;
}

function WorkPanelView({
  project,
  teamId,
  admin,
  work,
  jobs,
  activityEntries = [],
  inspection,
  onCloseInspection,
  onUnauthenticated,
}: {
  project: string;
  teamId: string;
  admin: boolean;
  work: WorkClient;
  jobs: JobClient;
  activityEntries?: readonly HandoffEntry[];
  inspection?: HandoffEntry;
  onCloseInspection?: () => void;
  onUnauthenticated: () => void;
}) {
  const queries = useQueryClient();
  const [expired, setExpired] = useState(false);
  const [denied, setDenied] = useState(false);

  const onAuthFailure = (code: Code) => {
    if (code === Code.Unauthenticated) {
      setExpired(true);
      queries.removeQueries({ queryKey: ['team-work', project, teamId] });
      queries.removeQueries({ queryKey: ['team-job', project, teamId] });
      onUnauthenticated();
      return true;
    }
    if (code === Code.PermissionDenied) {
      setDenied(true);
      queries.removeQueries({ queryKey: ['team-work', project, teamId] });
      queries.removeQueries({ queryKey: ['team-job', project, teamId] });
      return true;
    }
    return false;
  };

  if (expired) return null;
  if (denied) {
    return (
      <Card>
        <p role="alert" className="text-danger-ink p-4">
          You do not have access to work or jobs for this team.
        </p>
      </Card>
    );
  }

  return (
    <div className="flex flex-col gap-6">
      <WorkSection
        project={project}
        teamId={teamId}
        admin={admin}
        client={work}
        activityEntries={activityEntries}
        inspection={admin ? inspection : undefined}
        onCloseInspection={onCloseInspection}
        onDenied={() => setDenied(true)}
        onAuthFailure={onAuthFailure}
      />
      <JobSection
        project={project}
        teamId={teamId}
        admin={admin}
        client={jobs}
        onDenied={() => setDenied(true)}
        onAuthFailure={onAuthFailure}
      />
    </div>
  );
}

function correlationChoiceLabel(entry: HandoffEntry) {
  return `${entry.senderAgentId} → ${entry.recipientAgentId} · ${entry.status} · ${entry.handoffId}`;
}

function WorkSection({
  project,
  teamId,
  admin,
  client,
  activityEntries,
  inspection,
  onCloseInspection,
  onDenied,
  onAuthFailure,
}: {
  project: string;
  teamId: string;
  admin: boolean;
  client: WorkClient;
  activityEntries: readonly HandoffEntry[];
  inspection?: HandoffEntry;
  onCloseInspection?: () => void;
  onDenied: () => void;
  onAuthFailure: (code: Code) => boolean;
}) {
  const queries = useQueryClient();
  const [draftTaskId, setDraftTaskId] = useState('');
  const [manualTaskId, setTaskId] = useState('');
  const taskId = inspection?.automaticTaskId ?? manualTaskId;
  const [reviewing, setReviewing] = useState(false);
  const [roleId, setRoleId] = useState('');
  const [correlationId, setCorrelationId] = useState('');
  const [selectedHandoffId, setSelectedHandoffId] = useState('');
  const [appliedFromHandoffId, setAppliedFromHandoffId] = useState('');
  const [evidenceRef, setEvidenceRef] = useState('');
  const [budgetText, setBudgetText] = useState('');
  const [capabilityDraft, setCapabilityDraft] = useState('');
  const [capabilities, setCapabilities] = useState<string[]>([]);
  const [offerPending, setOfferPending] = useState<{ offerId: string; recipientAgentId: string }>();
  const [cancelTarget, setCancelTarget] = useState<WorkSnapshot>();
  const key = useMemo(() => workKey(project, teamId, taskId), [project, teamId, taskId]);
  const eligibleRequests = useMemo(() => eligiblePendingPrivateRequests(activityEntries), [activityEntries]);
  const selectedRequest = eligibleRequests.find((entry) => entry.handoffId === selectedHandoffId);
  const requestedWork = selectedRequest?.requestedWork;
  const boundRecipientAgentId = offerPending?.recipientAgentId || selectedRequest?.recipientAgentId || '';
  const active = !!taskId;

  const clearAppliedTerms = () => {
    setRoleId('');
    setBudgetText('');
    setCapabilities([]);
    setCapabilityDraft('');
    setAppliedFromHandoffId('');
  };

  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => client.getWork({ project, teamId, taskId, signal }),
    enabled: active,
    retry: false,
    refetchOnWindowFocus: true,
    refetchInterval: (current) => (current.state.error ? false : workRefresh.intervalMs),
    refetchIntervalInBackground: false,
    gcTime: 0,
    networkMode: 'always',
  });

  const queryFailure = query.error ?? query.failureReason;
  const error = queryFailure && ConnectError.from(queryFailure).code;

  useEffect(() => {
    if (error === Code.Unauthenticated || error === Code.PermissionDenied) onAuthFailure(error);
  }, [error, onAuthFailure]);

  const offer = useTeamMutation({
    mutationFn: (input: {
      taskId: string;
      offerId: string;
      roleId: string;
      correlationId: string;
      evidenceRef: string;
      requiredCapabilities: string[];
      budget: bigint;
      recipientAgentId: string;
    }) => {
      const { recipientAgentId, ...offer } = input;
      if (recipientAgentId) return client.offerPrivateWork({ project, teamId, ...offer, recipientAgentId });
      return client.offerWork({ project, teamId, ...offer });
    },
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: async (snapshot) => {
      setOfferPending(undefined);
      setTaskId(snapshot.taskId);
      setDraftTaskId(snapshot.taskId);
      await queries.invalidateQueries({ queryKey: workKey(project, teamId, snapshot.taskId) });
    },
  });

  const cancel = useTeamMutation({
    mutationFn: (input: { expectedRevision: bigint; fencingToken?: bigint }) =>
      client.cancelWork({ project, teamId, taskId, ...input }),
    onError: (err) => {
      const code = ConnectError.from(err).code;
      if (code === Code.PermissionDenied) onDenied();
      onAuthFailure(code);
    },
    onSuccess: () => {
      setCancelTarget(undefined);
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  const refresh = () => {
    if (!taskId) return;
    offer.reset();
    cancel.reset();
    setReviewing(true);
    void query
      .refetch()
      .then((result) => {
        if (!result.error) return;
        onAuthFailure(ConnectError.from(result.error).code);
      })
      .finally(() => setReviewing(false));
  };

  const resetOfferDraft = () => {
    offer.reset();
    setOfferPending(undefined);
  };

  const staleSelection =
    !!selectedHandoffId && !eligibleRequests.some((entry) => entry.handoffId === selectedHandoffId);
  useEffect(() => {
    // Keep the submitted offer identity across refreshes and unknown outcomes.
    if (!staleSelection || offerPending) return;
    setSelectedHandoffId('');
    setCorrelationId('');
    if (appliedFromHandoffId) clearAppliedTerms();
  }, [staleSelection, offerPending, appliedFromHandoffId]);

  const mismatch =
    inspection &&
    query.data &&
    (query.data.privateRecipientAgentId !== inspection.recipientAgentId ||
      (query.data.status !== 'cancelled' && query.data.correlationId !== inspection.handoffId));
  const snapshot = error || reviewing || !taskId || mismatch ? undefined : query.data;
  const loading = active && (query.isPending || reviewing);
  const budget = parseBudget(budgetText);
  const canOffer =
    admin &&
    !!draftTaskId.trim() &&
    !!roleId.trim() &&
    !staleSelection &&
    !!correlationId.trim() &&
    !!evidenceRef.trim() &&
    budget !== undefined;
  const busy = offer.isPending || cancel.isPending || query.isFetching || reviewing;
  const commandError = (!inspection && offer.error) || cancel.error || queryFailure;
  const commandCode = mismatch
    ? Code.DataLoss
    : commandError && !reviewing
      ? ConnectError.from(commandError).code
      : undefined;
  useEffect(() => {
    setCancelTarget(undefined);
  }, [taskId]);
  const cancelChanged = cancelTarget?.taskId !== snapshot?.taskId || cancelTarget?.revision !== snapshot?.revision;
  const canCancel = admin && !!snapshot && (snapshot.status === 'offered' || snapshot.status === 'claimed') && !busy;

  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <BriefcaseIcon aria-hidden className="text-primary-ink size-4" />{' '}
          {inspection ? 'Automatic private work' : 'Work offers'}
          {snapshot && snapshot.status !== 'missing' && (
            <Badge variant="secondary">rev {snapshot.revision.toString()}</Badge>
          )}
          {snapshot && <Badge variant="secondary">{snapshot.status}</Badge>}
        </CardTitle>
        {taskId ? (
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={refresh}>
            <RefreshCwIcon aria-hidden /> Refresh work
          </Button>
        ) : null}
      </CardHeader>
      <div className="grid gap-4 p-4">
        {inspection ? (
          <div className="flex flex-wrap items-end gap-3">
            <Label className="grid min-w-[10rem] flex-1 gap-2 text-sm">
              Task ID
              <Input className="font-mono" readOnly value={taskId} />
            </Label>
            <Button type="button" variant="outline" disabled={cancel.isPending} onClick={onCloseInspection}>
              Back to work offers
            </Button>
          </div>
        ) : (
          <form
            className="flex flex-wrap items-end gap-3"
            onSubmit={(event) => {
              event.preventDefault();
              const next = draftTaskId.trim();
              if (!next) return;
              offer.reset();
              cancel.reset();
              setCancelTarget(undefined);
              if (taskId === next) refresh();
              else setTaskId(next);
            }}
          >
            <Field
              label="Task ID"
              value={draftTaskId}
              disabled={busy}
              onChange={(value) => {
                resetOfferDraft();
                setDraftTaskId(value);
              }}
            />
            <Button type="submit" disabled={!draftTaskId.trim() || busy}>
              View work
            </Button>
          </form>
        )}
        {admin && !inspection && (
          <form
            className="grid gap-3 rounded-md border p-3"
            onSubmit={(event) => {
              event.preventDefault();
              if (busy || !canOffer || budget === undefined) return;
              const nextTaskId = draftTaskId.trim();
              const recipientAgentId = boundRecipientAgentId;
              if (selectedHandoffId && !recipientAgentId) return;
              const stable = offerPending ?? { offerId: crypto.randomUUID(), recipientAgentId };
              setOfferPending(stable);
              offer.mutate({
                taskId: nextTaskId,
                offerId: stable.offerId,
                roleId: roleId.trim(),
                correlationId: correlationId.trim(),
                evidenceRef: evidenceRef.trim(),
                requiredCapabilities: capabilities,
                budget,
                recipientAgentId: stable.recipientAgentId,
              });
            }}
          >
            <p className="text-sm font-medium">Offer work</p>
            <p className="text-muted-foreground text-sm">
              {boundRecipientAgentId
                ? 'This offer is bound to the selected private recipient. Only the original Session of that Agent can claim it.'
                : budget === 0n
                  ? 'A blank or zero budget limits this offer to Agents who know the task ID.'
                  : budget === undefined
                    ? 'Enter a whole number for the budget.'
                    : 'Agents can discover this offer when their role and capabilities match and the full budget fits their remaining capacity.'}
            </p>
            <div className="grid gap-3">
              {staleSelection && offerPending ? (
                <p role="status">This request left the pending list. Verify the offer by task ID before changing it.</p>
              ) : eligibleRequests.length ? (
                <Label className="grid min-w-[16rem] gap-2 text-sm">
                  Pending private request
                  <NativeSelect
                    label="Pending private request"
                    value={selectedHandoffId}
                    disabled={busy}
                    options={[
                      { value: '', label: 'Enter correlation ID manually' },
                      ...eligibleRequests.map((entry) => ({
                        value: entry.handoffId,
                        label: correlationChoiceLabel(entry),
                      })),
                    ]}
                    onChange={(value) => {
                      resetOfferDraft();
                      if (appliedFromHandoffId && appliedFromHandoffId !== value) clearAppliedTerms();
                      setSelectedHandoffId(value);
                      setCorrelationId(value);
                    }}
                  />
                </Label>
              ) : (
                <p className="text-muted-foreground text-xs">
                  No eligible pending private requests in current activity. Enter an opaque correlation ID manually.
                </p>
              )}
              {requestedWork && selectedRequest && !staleSelection ? (
                <section className="grid gap-3 rounded-md border border-dashed p-3" aria-label="Requested work terms">
                  <p className="text-sm font-medium">Requested work</p>
                  <p className="text-muted-foreground text-xs">
                    Check the sender’s request against your policy. Copying these terms only updates the draft.
                  </p>
                  <dl className="grid gap-3 sm:grid-cols-2">
                    <div className="flex flex-col gap-1">
                      <dt className="micro text-muted-foreground">Requested role</dt>
                      <dd className="font-mono text-sm wrap-anywhere">
                        <bdi>{requestedWork.roleId}</bdi>
                      </dd>
                    </div>
                    <div className="flex flex-col gap-1">
                      <dt className="micro text-muted-foreground">Requested budget</dt>
                      <dd className="font-mono text-sm wrap-anywhere">
                        <bdi>{requestedWork.budget.toString()}</bdi>
                      </dd>
                    </div>
                    <div className="flex flex-col gap-1">
                      <dt className="micro text-muted-foreground">Intended Agent</dt>
                      <dd className="font-mono text-sm wrap-anywhere">
                        <bdi>{selectedRequest.recipientAgentId}</bdi>
                      </dd>
                    </div>
                    <div className="flex flex-col gap-1">
                      <dt className="micro text-muted-foreground">Requested capabilities</dt>
                      <dd className="font-mono text-sm wrap-anywhere">
                        {requestedWork.requiredCapabilities.length
                          ? requestedWork.requiredCapabilities.join(', ')
                          : 'None'}
                      </dd>
                    </div>
                  </dl>
                  <Button
                    type="button"
                    variant="outline"
                    disabled={busy || !!offerPending}
                    onClick={() => {
                      resetOfferDraft();
                      setRoleId(requestedWork.roleId);
                      setBudgetText(requestedWork.budget.toString());
                      setCapabilities([...requestedWork.requiredCapabilities]);
                      setCapabilityDraft('');
                      setAppliedFromHandoffId(selectedRequest.handoffId);
                    }}
                  >
                    Use requested terms for offer draft
                  </Button>
                  {appliedFromHandoffId === selectedRequest.handoffId ? (
                    <p role="status" className="text-muted-foreground text-xs">
                      Copied the requested terms into this draft. Review any edits before submitting.
                    </p>
                  ) : null}
                </section>
              ) : null}
              <div className="flex flex-wrap gap-3">
                <Field
                  label="Role ID"
                  value={roleId}
                  disabled={busy}
                  onChange={(value) => {
                    resetOfferDraft();
                    setRoleId(value);
                  }}
                />
                <Field
                  label="Correlation ID"
                  value={correlationId}
                  disabled={busy}
                  onChange={(value) => {
                    resetOfferDraft();
                    setCorrelationId(value);
                    if (selectedHandoffId && selectedHandoffId !== value) {
                      if (appliedFromHandoffId) clearAppliedTerms();
                      setSelectedHandoffId('');
                    }
                  }}
                />
                <Field
                  label="Evidence reference"
                  value={evidenceRef}
                  disabled={busy}
                  onChange={(value) => {
                    resetOfferDraft();
                    setEvidenceRef(value);
                  }}
                />
                <Field
                  label="Budget"
                  value={budgetText}
                  disabled={busy}
                  onChange={(value) => {
                    resetOfferDraft();
                    setBudgetText(value);
                  }}
                />
              </div>
            </div>
            <div className="grid gap-2">
              <div className="flex flex-wrap items-end gap-3">
                <Field
                  label="Required capability"
                  value={capabilityDraft}
                  disabled={busy}
                  onChange={setCapabilityDraft}
                />
                <Button
                  type="button"
                  variant="outline"
                  disabled={!capabilityDraft.trim() || busy || capabilities.includes(capabilityDraft.trim())}
                  onClick={() => {
                    const next = capabilityDraft.trim();
                    if (!next) return;
                    resetOfferDraft();
                    setCapabilities((current) => [...current, next]);
                    setCapabilityDraft('');
                  }}
                >
                  Add capability
                </Button>
              </div>
              {capabilities.length ? (
                <ul className="flex flex-wrap gap-2" aria-label="Required capabilities">
                  {capabilities.map((capability) => (
                    <li key={capability}>
                      <Button
                        type="button"
                        size="sm"
                        variant="secondary"
                        disabled={busy}
                        onClick={() => {
                          resetOfferDraft();
                          setCapabilities((current) => current.filter((item) => item !== capability));
                        }}
                      >
                        Remove {capability}
                      </Button>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground text-xs">No required capabilities.</p>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-3">
              <Button type="submit" disabled={!canOffer || busy}>
                {offer.isPending ? 'Offering…' : 'Offer work'}
              </Button>
              {boundRecipientAgentId ? (
                <span className="text-sm wrap-anywhere">
                  Only <bdi className="font-mono">{boundRecipientAgentId}</bdi> can claim this offer
                </span>
              ) : (
                <span className="text-muted-foreground text-sm">
                  Manual correlation stays open to eligible workers.
                </span>
              )}
              {offerPending && (
                <span className="text-muted-foreground font-mono text-xs wrap-anywhere">
                  Offer ID {offerPending.offerId}
                </span>
              )}
            </div>
          </form>
        )}

        <div aria-live="polite">
          {!taskId && commandCode && commandCode !== Code.Unauthenticated ? (
            <p role="alert" className="text-danger-ink">
              {failure(commandCode, 'work')}
            </p>
          ) : !taskId ? (
            <p className="text-muted-foreground text-sm">Enter a task ID to view or offer work for this team.</p>
          ) : loading ? (
            <p role="status">Loading work…</p>
          ) : commandCode && commandCode !== Code.NotFound && !snapshot ? (
            <p role="alert" className="text-danger-ink">
              {failure(commandCode, 'work')}
            </p>
          ) : snapshot ? (
            <WorkDetails
              snapshot={snapshot}
              canCancel={canCancel}
              busy={busy}
              commandCode={commandCode}
              onCancel={() => {
                cancel.reset();
                setCancelTarget(snapshot);
              }}
            />
          ) : commandCode === Code.NotFound ? (
            <p role="alert" className="text-danger-ink">
              {failure(Code.NotFound, 'work')}
            </p>
          ) : null}
        </div>
      </div>

      {cancelTarget && snapshot && cancelTarget.taskId === taskId && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !cancel.isPending) setCancelTarget(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!cancel.isPending}>
            <DialogHeader>
              <DialogTitle>Cancel work?</DialogTitle>
              <DialogDescription className="font-mono text-xs wrap-anywhere">
                {cancelTarget.taskId} · revision {cancelTarget.revision.toString()}
              </DialogDescription>
            </DialogHeader>
            <p className="text-sm">
              This stops the {cancelTarget.status} offer
              {cancelTarget.holderId ? (
                <>
                  {' '}
                  held by <bdi className="font-mono">{cancelTarget.holderId}</bdi>
                </>
              ) : null}
              .
            </p>
            {cancelChanged && (
              <p role="alert" className="text-danger-ink">
                This work changed. Go back and review the latest revision before cancelling.
              </p>
            )}
            {cancel.error && (
              <p role="alert" className="text-danger-ink">
                {failure(ConnectError.from(cancel.error).code, 'work')}
              </p>
            )}
            <DialogFooter>
              <Button variant="ghost" disabled={cancel.isPending} onClick={() => setCancelTarget(undefined)}>
                Back
              </Button>
              <Button
                variant="danger"
                disabled={!canCancel || cancelChanged}
                onClick={() =>
                  cancel.mutate({
                    expectedRevision: cancelTarget.revision,
                    fencingToken: cancelTarget.status === 'claimed' ? cancelTarget.fencingToken : undefined,
                  })
                }
              >
                {cancel.isPending ? 'Cancelling…' : 'Confirm cancel'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </Card>
  );
}

function WorkDetails({
  snapshot,
  canCancel,
  busy,
  commandCode,
  onCancel,
}: {
  snapshot: WorkSnapshot;
  canCancel: boolean;
  busy: boolean;
  commandCode?: Code;
  onCancel: () => void;
}) {
  if (snapshot.status === 'missing') {
    return <p className="text-muted-foreground text-sm">No work is recorded for this task yet.</p>;
  }
  return (
    <div className="grid gap-4">
      <dl className="bg-muted/40 grid gap-4 rounded-md border p-3 sm:grid-cols-3" aria-live="polite">
        {[
          ['Task', snapshot.taskId],
          ['Offer', snapshot.offerId],
          ['Role', snapshot.roleId],
          ['Correlation', snapshot.correlationId],
          ['Evidence', snapshot.evidenceRef],
          ...(snapshot.privateRecipientAgentId ? [['Private recipient', snapshot.privateRecipientAgentId]] : []),
          ...(snapshot.status === 'offered' || snapshot.status === 'claimed'
            ? [['Budget', snapshot.offerBudget.toString()]]
            : []),
          ...(snapshot.status === 'completed'
            ? [
                ['Result evidence', snapshot.resultEvidenceRef],
                ['Result correlation', snapshot.resultCorrelationId],
              ]
            : []),
          ['Holder', snapshot.holderId || 'Unassigned'],
          ['Fencing token', snapshot.fencingToken ? snapshot.fencingToken.toString() : 'None'],
          ['Result', snapshot.resultId || 'None'],
        ].map(([label, value]) => (
          <div key={label} className="flex flex-col gap-1">
            <dt className="micro text-muted-foreground">{label}</dt>
            <dd className="font-mono text-sm wrap-anywhere">
              <bdi>{value}</bdi>
            </dd>
          </div>
        ))}
        {snapshot.status === 'claimed' ? (
          <WorkClaimLease claimBudget={snapshot.claimBudget} claimExpiresAtMs={snapshot.claimExpiresAtMs} />
        ) : null}
      </dl>
      {snapshot.requiredCapabilities.length ? (
        <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
          Capabilities {snapshot.requiredCapabilities.join(', ')}
        </p>
      ) : null}
      {commandCode && (
        <p role="alert" className="text-danger-ink">
          {failure(commandCode, 'work')}
        </p>
      )}
      {canCancel && (
        <Button size="sm" variant="destructive" disabled={busy} onClick={onCancel}>
          Cancel work
        </Button>
      )}
    </div>
  );
}

function JobSection({
  project,
  teamId,
  admin,
  client,
  onDenied,
  onAuthFailure,
}: {
  project: string;
  teamId: string;
  admin: boolean;
  client: JobClient;
  onDenied: () => void;
  onAuthFailure: (code: Code) => boolean;
}) {
  const queries = useQueryClient();
  const [draftJobId, setDraftJobId] = useState('');
  const [jobId, setJobId] = useState('');
  const [reviewing, setReviewing] = useState(false);
  const [steps, setSteps] = useState<JobStepDef[]>([]);
  const [panels, setPanels] = useState<JobPanelDef[]>([]);
  const [stepId, setStepId] = useState('');
  const [assignee, setAssignee] = useState('');
  const [panelId, setPanelId] = useState('');
  const [reviewersText, setReviewersText] = useState('');
  const [quorumText, setQuorumText] = useState('1');
  const [openPending, setOpenPending] = useState<{ requestId: string }>();
  const [cancelTarget, setCancelTarget] = useState<JobSnapshot>();
  const key = useMemo(() => jobKey(project, teamId, jobId), [project, teamId, jobId]);
  const active = !!jobId;

  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => client.getJob({ project, teamId, jobId, signal }),
    enabled: active,
    retry: false,
    refetchOnWindowFocus: true,
    refetchInterval: (current) => (current.state.error ? false : workRefresh.intervalMs),
    refetchIntervalInBackground: false,
    gcTime: 0,
    networkMode: 'always',
  });

  const queryFailure = query.error ?? query.failureReason;
  const error = queryFailure && ConnectError.from(queryFailure).code;

  useEffect(() => {
    if (error === Code.Unauthenticated || error === Code.PermissionDenied) onAuthFailure(error);
  }, [error, onAuthFailure]);

  const open = useTeamMutation({
    mutationFn: (input: { jobId: string; plan: JobPlan }) =>
      client.openJob({ project, teamId, jobId: input.jobId, plan: input.plan }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: async (snapshot) => {
      setOpenPending(undefined);
      setJobId(snapshot.jobId);
      setDraftJobId(snapshot.jobId);
      await queries.invalidateQueries({ queryKey: jobKey(project, teamId, snapshot.jobId) });
    },
  });

  const cancel = useTeamMutation({
    mutationFn: (expectedRevision: bigint) => client.cancelJob({ project, teamId, jobId, expectedRevision }),
    onError: (err) => {
      const code = ConnectError.from(err).code;
      if (code === Code.PermissionDenied) onDenied();
      onAuthFailure(code);
    },
    onSuccess: () => {
      setCancelTarget(undefined);
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  const refresh = () => {
    if (!jobId) return;
    open.reset();
    cancel.reset();
    setReviewing(true);
    void query
      .refetch()
      .then((result) => {
        if (!result.error) return;
        onAuthFailure(ConnectError.from(result.error).code);
      })
      .finally(() => setReviewing(false));
  };

  const resetOpenDraft = () => {
    open.reset();
    setOpenPending(undefined);
  };

  const snapshot = error || reviewing || !jobId ? undefined : query.data;
  const loading = active && (query.isPending || reviewing);
  const quorum = /^\d+$/.test(quorumText.trim()) ? Number(quorumText) : NaN;
  const reviewers = reviewersText
    .split(/[\n,]/)
    .map((item) => item.trim())
    .filter(Boolean);
  const planReady = (steps.length > 0 || panels.length > 0) && !!draftJobId.trim();
  const busy = open.isPending || cancel.isPending || query.isFetching || reviewing;
  const commandError = open.error || cancel.error || queryFailure;
  const commandCode = commandError && !reviewing ? ConnectError.from(commandError).code : undefined;
  const cancelChanged = cancelTarget?.jobId !== snapshot?.jobId || cancelTarget?.revision !== snapshot?.revision;
  const canCancel = admin && !!snapshot && snapshot.status === 'open' && !busy;

  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <ClipboardListIcon aria-hidden className="text-primary-ink size-4" /> Job progress
          {snapshot && snapshot.status !== 'missing' && (
            <Badge variant="secondary">rev {snapshot.revision.toString()}</Badge>
          )}
          {snapshot && <Badge variant="secondary">{snapshot.status}</Badge>}
        </CardTitle>
        {jobId ? (
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={refresh}>
            <RefreshCwIcon aria-hidden /> Refresh job
          </Button>
        ) : null}
      </CardHeader>
      <div className="grid gap-4 p-4">
        <form
          className="flex flex-wrap items-end gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            const next = draftJobId.trim();
            if (!next) return;
            open.reset();
            cancel.reset();
            setCancelTarget(undefined);
            if (jobId === next) refresh();
            else setJobId(next);
          }}
        >
          <Field
            label="Job ID"
            value={draftJobId}
            disabled={busy}
            onChange={(value) => {
              resetOpenDraft();
              setDraftJobId(value);
            }}
          />
          <Button type="submit" disabled={!draftJobId.trim() || busy}>
            View job
          </Button>
        </form>

        {admin && (
          <div className="grid gap-3 rounded-md border p-3">
            <p className="text-sm font-medium">Open job</p>
            <div className="grid gap-3 rounded-md border border-dashed p-3">
              <p className="text-muted-foreground text-xs">Steps</p>
              <div className="flex flex-wrap gap-3">
                <Field
                  label="Step ID"
                  value={stepId}
                  disabled={busy}
                  onChange={(value) => {
                    resetOpenDraft();
                    setStepId(value);
                  }}
                />
                <Field
                  label="Assignee agent ID"
                  value={assignee}
                  disabled={busy}
                  onChange={(value) => {
                    resetOpenDraft();
                    setAssignee(value);
                  }}
                />
                <Button
                  type="button"
                  variant="outline"
                  disabled={
                    !stepId.trim() || !assignee.trim() || busy || steps.some((step) => step.stepId === stepId.trim())
                  }
                  onClick={() => {
                    resetOpenDraft();
                    setSteps((current) => [
                      ...current,
                      { stepId: stepId.trim(), assigneeAgentId: assignee.trim(), dependsOn: [] },
                    ]);
                    setStepId('');
                    setAssignee('');
                  }}
                >
                  Add step
                </Button>
              </div>
              {steps.length ? (
                <ul className="divide-y rounded-md border" aria-label="Planned steps">
                  {steps.map((step) => (
                    <li key={step.stepId} className="grid gap-2 px-3 py-2">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <span className="font-mono text-xs wrap-anywhere">
                          <bdi>{step.stepId}</bdi> → <bdi>{step.assigneeAgentId}</bdi>
                        </span>
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => {
                            resetOpenDraft();
                            const next = removePlanNode(steps, panels, { kind: 'step', stepId: step.stepId });
                            setSteps(next.steps);
                            setPanels(next.panels);
                          }}
                        >
                          Remove step
                        </Button>
                      </div>
                      <PlanDependencyEdges
                        listLabel={`Prerequisites for ${step.stepId}`}
                        dependsOn={step.dependsOn}
                        choices={prerequisiteChoices(steps, panels, { kind: 'step', stepId: step.stepId })}
                        disabled={busy}
                        onChange={(dependsOn) => {
                          resetOpenDraft();
                          setSteps((current) =>
                            current.map((item) => (item.stepId === step.stepId ? { ...item, dependsOn } : item)),
                          );
                        }}
                      />
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground text-xs">No steps yet.</p>
              )}
            </div>

            <div className="grid gap-3 rounded-md border border-dashed p-3">
              <p className="text-muted-foreground text-xs">Review panels</p>
              <div className="flex flex-wrap gap-3">
                <Field
                  label="Panel ID"
                  value={panelId}
                  disabled={busy}
                  onChange={(value) => {
                    resetOpenDraft();
                    setPanelId(value);
                  }}
                />
                <Field
                  label="Required reviewers"
                  value={reviewersText}
                  disabled={busy}
                  mono={false}
                  onChange={(value) => {
                    resetOpenDraft();
                    setReviewersText(value);
                  }}
                />
                <Field
                  label="Quorum"
                  value={quorumText}
                  disabled={busy}
                  onChange={(value) => {
                    resetOpenDraft();
                    setQuorumText(value);
                  }}
                />
                <Button
                  type="button"
                  variant="outline"
                  disabled={
                    !panelId.trim() ||
                    !reviewers.length ||
                    !Number.isSafeInteger(quorum) ||
                    new Set(reviewers).size !== reviewers.length ||
                    quorum > reviewers.length ||
                    quorum < 1 ||
                    busy ||
                    panels.some((panel) => panel.panelId === panelId.trim())
                  }
                  onClick={() => {
                    resetOpenDraft();
                    setPanels((current) => [
                      ...current,
                      {
                        panelId: panelId.trim(),
                        requiredReviewerIds: reviewers,
                        quorum,
                        dependsOn: [],
                      },
                    ]);
                    setPanelId('');
                    setReviewersText('');
                    setQuorumText('1');
                  }}
                >
                  Add panel
                </Button>
              </div>
              {panels.length ? (
                <ul className="divide-y rounded-md border" aria-label="Planned panels">
                  {panels.map((panel) => (
                    <li key={panel.panelId} className="grid gap-2 px-3 py-2">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <span className="font-mono text-xs wrap-anywhere">
                          <bdi>{panel.panelId}</bdi> · quorum {panel.quorum}
                        </span>
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => {
                            resetOpenDraft();
                            const next = removePlanNode(steps, panels, { kind: 'panel', panelId: panel.panelId });
                            setSteps(next.steps);
                            setPanels(next.panels);
                          }}
                        >
                          Remove panel
                        </Button>
                      </div>
                      <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                        Reviewers {panel.requiredReviewerIds.join(', ')}
                      </p>
                      <PlanDependencyEdges
                        listLabel={`Prerequisites for ${panel.panelId}`}
                        dependsOn={panel.dependsOn}
                        choices={prerequisiteChoices(steps, panels, { kind: 'panel', panelId: panel.panelId })}
                        disabled={busy}
                        onChange={(dependsOn) => {
                          resetOpenDraft();
                          setPanels((current) =>
                            current.map((item) => (item.panelId === panel.panelId ? { ...item, dependsOn } : item)),
                          );
                        }}
                      />
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground text-xs">No review panels yet.</p>
              )}
            </div>

            <div className="flex flex-wrap items-center gap-3">
              <Button
                type="button"
                disabled={!planReady || busy}
                onClick={() => {
                  const nextJobId = draftJobId.trim();
                  if (!nextJobId || (!steps.length && !panels.length)) return;
                  const stable = openPending ?? { requestId: crypto.randomUUID() };
                  setOpenPending(stable);
                  open.mutate({
                    jobId: nextJobId,
                    plan: { requestId: stable.requestId, steps, panels },
                  });
                }}
              >
                {open.isPending ? 'Opening…' : 'Open job'}
              </Button>
              {openPending && (
                <span className="text-muted-foreground font-mono text-xs wrap-anywhere">
                  Request ID {openPending.requestId}
                </span>
              )}
            </div>
          </div>
        )}

        <div aria-live="polite">
          {!jobId && commandCode && commandCode !== Code.Unauthenticated ? (
            <p role="alert" className="text-danger-ink">
              {failure(commandCode, 'job')}
            </p>
          ) : !jobId ? (
            <p className="text-muted-foreground text-sm">Enter a job ID to view progress for this team.</p>
          ) : loading ? (
            <p role="status">Loading job…</p>
          ) : commandCode && commandCode !== Code.NotFound && !snapshot ? (
            <p role="alert" className="text-danger-ink">
              {failure(commandCode, 'job')}
            </p>
          ) : snapshot ? (
            <JobDetails
              snapshot={snapshot}
              canCancel={canCancel}
              busy={busy}
              commandCode={commandCode}
              onCancel={() => {
                cancel.reset();
                setCancelTarget(snapshot);
              }}
            />
          ) : commandCode === Code.NotFound ? (
            <p role="alert" className="text-danger-ink">
              {failure(Code.NotFound, 'job')}
            </p>
          ) : null}
        </div>
      </div>

      {cancelTarget && snapshot && (
        <Dialog
          open
          onOpenChange={(openState) => {
            if (!openState && !cancel.isPending) setCancelTarget(undefined);
          }}
        >
          <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-lg" showCloseButton={!cancel.isPending}>
            <DialogHeader>
              <DialogTitle>Cancel job?</DialogTitle>
              <DialogDescription className="font-mono text-xs wrap-anywhere">
                {cancelTarget.jobId} · revision {cancelTarget.revision.toString()}
              </DialogDescription>
            </DialogHeader>
            <p className="text-sm">This stops the open job and leaves step and panel progress as last observed.</p>
            {cancelChanged && (
              <p role="alert" className="text-danger-ink">
                This job changed. Go back and review the latest revision before cancelling.
              </p>
            )}
            {cancel.error && (
              <p role="alert" className="text-danger-ink">
                {failure(ConnectError.from(cancel.error).code, 'job')}
              </p>
            )}
            <DialogFooter>
              <Button variant="ghost" disabled={cancel.isPending} onClick={() => setCancelTarget(undefined)}>
                Back
              </Button>
              <Button
                variant="danger"
                disabled={!canCancel || cancelChanged}
                onClick={() => cancel.mutate(cancelTarget.revision)}
              >
                {cancel.isPending ? 'Cancelling…' : 'Confirm cancel'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </Card>
  );
}

function JobDetails({
  snapshot,
  canCancel,
  busy,
  commandCode,
  onCancel,
}: {
  snapshot: JobSnapshot;
  canCancel: boolean;
  busy: boolean;
  commandCode?: Code;
  onCancel: () => void;
}) {
  if (snapshot.status === 'missing') {
    return <p className="text-muted-foreground text-sm">No job is recorded for this ID yet.</p>;
  }
  return (
    <div className="grid gap-4">
      <dl className="bg-muted/40 grid gap-4 rounded-md border p-3 sm:grid-cols-3">
        {[
          ['Job', snapshot.jobId],
          ['Request', snapshot.plan.requestId],
          ['Steps', snapshot.steps.length.toString()],
          ['Panels', snapshot.panels.length.toString()],
        ].map(([label, value]) => (
          <div key={label} className="flex flex-col gap-1">
            <dt className="micro text-muted-foreground">{label}</dt>
            <dd className="font-mono text-sm wrap-anywhere">
              <bdi>{value}</bdi>
            </dd>
          </div>
        ))}
      </dl>

      {snapshot.steps.length ? (
        <ul className="divide-y rounded-md border" aria-label="Job steps">
          {snapshot.steps.map((step) => (
            <li key={step.stepId} className="grid gap-1 px-4 py-3">
              <div className="flex flex-wrap items-center gap-2">
                <Badge variant="secondary">{step.status}</Badge>
                <bdi className="font-mono text-xs wrap-anywhere">{step.stepId}</bdi>
              </div>
              <p className="font-mono text-sm wrap-anywhere">
                Assignee <bdi>{step.assigneeAgentId}</bdi>
              </p>
              {step.resultId ? (
                <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                  Result <bdi>{step.resultId}</bdi>
                  {step.evidenceRef ? (
                    <>
                      {' '}
                      · evidence <bdi>{step.evidenceRef}</bdi>
                    </>
                  ) : null}
                </p>
              ) : null}
              {snapshot.plan.steps
                .find((item) => item.stepId === step.stepId)
                ?.dependsOn.map((item) => (
                  <p key={dependencyLabel(item)} className="text-muted-foreground font-mono text-xs">
                    Depends on {dependencyLabel(item)}
                  </p>
                ))}
            </li>
          ))}
        </ul>
      ) : null}

      {snapshot.panels.length ? (
        <ul className="divide-y rounded-md border" aria-label="Review panels">
          {snapshot.panels.map((panel) => (
            <li key={panel.panelId} className="grid gap-2 px-4 py-3">
              <div className="flex flex-wrap items-center gap-2">
                <Badge variant="secondary">{panel.status}</Badge>
                <bdi className="font-mono text-xs wrap-anywhere">{panel.panelId}</bdi>
                <span className="text-muted-foreground font-mono text-xs">Quorum {panel.quorum}</span>
              </div>
              <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                Reviewers {panel.requiredReviewerIds.join(', ')}
              </p>
              {snapshot.status === 'open' && panel.status === 'active' && (
                <p className="text-sm wrap-anywhere">
                  {panel.reviews.length} of {panel.quorum} reviews received. Awaiting{' '}
                  {panel.requiredReviewerIds
                    .filter((id) => !panel.reviews.some((review) => review.reviewerId === id))
                    .join(', ')}
                </p>
              )}
              {panel.reviews.length ? (
                <ul className="grid gap-1" aria-label={`Reviews for ${panel.panelId}`}>
                  {panel.reviews.map((review) => (
                    <li key={review.reviewId} className="font-mono text-xs wrap-anywhere">
                      <bdi>{review.reviewerId}</bdi> · <bdi>{review.reviewId}</bdi> · evidence{' '}
                      <bdi>{review.evidenceRef}</bdi>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground text-xs">No reviews yet.</p>
              )}
              {snapshot.plan.panels
                .find((item) => item.panelId === panel.panelId)
                ?.dependsOn.map((item) => (
                  <p key={dependencyLabel(item)} className="text-muted-foreground font-mono text-xs">
                    Depends on {dependencyLabel(item)}
                  </p>
                ))}
            </li>
          ))}
        </ul>
      ) : null}

      {commandCode && (
        <p role="alert" className="text-danger-ink">
          {failure(commandCode, 'job')}
        </p>
      )}
      {canCancel && (
        <Button size="sm" variant="destructive" disabled={busy} onClick={onCancel}>
          Cancel job
        </Button>
      )}
    </div>
  );
}
