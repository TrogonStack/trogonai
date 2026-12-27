import { Code, ConnectError } from '@connectrpc/connect';
import { useMutation } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { Trash2Icon } from 'lucide-react';
import { useRef, useState } from 'react';

import { ConfirmDialog } from '@/components/confirm-dialog';
import { FaultAlert } from '@/components/fault-alert';
import { TextField } from '@/components/field';
import { Button } from '@/components/ui/button';

import { useBoardClient } from '../context';
import { DraftForm, draftOf, requestOf, type IssueDraft } from './draft-form';
import { newId } from './model';
import { useInvalidateIssues } from './mutations';
import { useCanManageQuery } from './queries';

type Open = (boardId: string, issueId: string) => void;

export function CloneSection({
  boardId,
  issue,
  steps,
  onOpenIssue,
}: {
  boardId: string;
  issue: board.Issue;
  steps: readonly board.BoardWorkflowStep[];
  onOpenIssue: Open;
}) {
  const client = useBoardClient();
  const [destination, setDestination] = useState(boardId);
  const [channel, setChannel] = useState(issue.channel);
  const [prepared, setPrepared] = useState<{ request: board.CloneIssueRequest; revision: bigint; state: number }>();
  const attempt = useRef<{ fingerprint: string; key: string }>(undefined);
  const generation = useRef(0);
  const prepare = useMutation({
    mutationFn: (_target: number) =>
      client.prepareIssueClone({
        boardId,
        issueId: issue.id,
        destinationBoardId: destination.trim(),
        ...(channel.trim() ? { destinationChannel: channel.trim() } : {}),
      }),
    onSuccess: (request, target) => {
      if (target === generation.current) setPrepared({ request, revision: issue.revision, state: issue.state });
    },
  });
  // A proposal was made for one destination, so changing where the clone goes drops it, even one still on its way.
  const retarget = (change: () => void) => {
    change();
    generation.current += 1;
    setPrepared(undefined);
    prepare.reset();
  };
  const create = useMutation({
    mutationFn: (draft: IssueDraft) => {
      const fingerprint = JSON.stringify([destination, draft, String(prepared?.request.sourceRevision)]);
      if (attempt.current?.fingerprint !== fingerprint) attempt.current = { fingerprint, key: newId('clone-web') };
      const target = prepared?.request.draft?.boardId || destination.trim();
      return client.cloneIssue({
        boardId,
        issueId: issue.id,
        sourceRevision: prepared!.request.sourceRevision,
        draft: requestOf(target, draft, attempt.current.key),
      });
    },
    onSuccess: (created) => onOpenIssue(prepared?.request.draft?.boardId || destination.trim(), created.id),
  });
  // A draft made from an earlier state of the source no longer describes it, so it is dropped.
  const stale = prepared && (prepared.state !== issue.state || prepared.revision !== issue.revision);
  const draft = stale ? undefined : prepared;
  return (
    <section aria-label="Clone issue" className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Clone issue</h2>
      <TextField
        id="clone-destination"
        label="Destination board"
        value={destination}
        onChange={(value) => retarget(() => setDestination(value))}
      />
      <TextField
        id="clone-channel"
        label="Destination channel"
        value={channel}
        onChange={(value) => retarget(() => setChannel(value))}
      />
      <Button
        type="button"
        variant="outline"
        className="w-fit"
        disabled={prepare.isPending || !destination.trim()}
        onClick={() => prepare.mutate(generation.current)}
      >
        Prepare clone
      </Button>
      {prepare.error ? <FaultAlert error={prepare.error} /> : null}
      {draft ? (
        <>
          <DraftForm
            key={String(draft.request.sourceRevision)}
            boardId={draft.request.draft?.boardId || destination.trim()}
            steps={steps}
            initial={draftOf(draft.request.draft!)}
            submitLabel="Create clone"
            pending={create.isPending}
            onSubmit={(value) => create.mutate(value)}
          />
          {create.error ? <FaultAlert error={create.error} /> : null}
        </>
      ) : null}
    </section>
  );
}

export function TransferSection({
  boardId,
  issue,
  onOpenIssue,
}: {
  boardId: string;
  issue: board.Issue;
  onOpenIssue: Open;
}) {
  const client = useBoardClient();
  const [destination, setDestination] = useState('');
  const attempt = useRef<{ destination: string; key: string }>(undefined);
  const transfer = useMutation({
    mutationFn: (target: string) => {
      if (attempt.current?.destination !== target)
        attempt.current = { destination: target, key: newId('transfer-web') };
      return client.transferIssue({
        boardId,
        issueId: issue.id,
        destinationBoardId: target,
        ifRevision: issue.revision,
        idempotencyKey: attempt.current.key,
      });
    },
    onSuccess: (receipt) => {
      const to = receipt.destination;
      if (to) onOpenIssue(to.boardId, to.issueId);
    },
  });
  return (
    <section aria-label="Transfer issue" className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Transfer issue</h2>
      <TextField id="transfer-destination" label="Destination board" value={destination} onChange={setDestination} />
      <Button
        type="button"
        variant="outline"
        className="w-fit"
        disabled={transfer.isPending || !destination.trim()}
        onClick={() => transfer.mutate(destination.trim())}
      >
        Transfer issue
      </Button>
      {transfer.error ? <FaultAlert error={transfer.error} /> : null}
    </section>
  );
}

/** Deletion is offered only to a reader who can manage the board; a 404 after revocation re-checks access. */
export function DeleteSection({
  boardId,
  issue,
  onDeleted,
}: {
  boardId: string;
  issue: board.Issue;
  onDeleted: () => void;
}) {
  const client = useBoardClient();
  const invalidate = useInvalidateIssues(boardId);
  const [confirming, setConfirming] = useState(false);
  const canManage = useCanManageQuery(boardId, issue.channel);
  const remove = useMutation({
    mutationFn: () => client.deleteIssue({ boardId, issueId: issue.id, ifRevision: issue.revision }),
    onSuccess: () => {
      setConfirming(false);
      void invalidate();
      onDeleted();
    },
    onError: (error) => {
      if (ConnectError.from(error).code === Code.NotFound) void canManage.refetch();
    },
  });
  if (!canManage.data) return null;
  return (
    <section aria-label="Delete issue" className="flex flex-col gap-2">
      <Button type="button" variant="destructive" className="w-fit" onClick={() => setConfirming(true)}>
        Delete issue
      </Button>
      <ConfirmDialog
        open={confirming}
        onOpenChange={(open) => {
          if (!open) remove.reset();
          setConfirming(open);
        }}
        icon={<Trash2Icon />}
        title="Delete this issue?"
        description={`#${issue.number} ${issue.title} will be permanently deleted.`}
        confirmLabel="Confirm deletion"
        onConfirm={() => remove.mutate()}
      >
        {remove.error ? <FaultAlert error={remove.error} /> : null}
      </ConfirmDialog>
    </section>
  );
}
