import { useMutation } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { FaultAlert } from '@/components/fault-alert';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';

import { useBoardClient } from '../context';
import { DraftForm, emptyDraft, requestOf } from './draft-form';
import { creatableStep, newId } from './model';
import { useInvalidateIssues } from './mutations';
import { useBoardChannelsQuery } from './queries';

export function Composer({
  boardId,
  steps,
  open,
  onOpenChange,
  onCreated,
}: {
  boardId: string;
  steps: readonly board.BoardWorkflowStep[];
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated: (issue: board.Issue) => void;
}) {
  const client = useBoardClient();
  const invalidate = useInvalidateIssues(boardId);
  const create = useMutation({
    mutationFn: (request: board.CreateIssueRequest) => client.createIssue(request),
    onSuccess: (issue) => {
      void invalidate();
      onOpenChange(false);
      onCreated(issue);
    },
  });
  const first = steps.find(creatableStep)?.id ?? '';
  const channels = useBoardChannelsQuery(boardId).data ?? [];
  const channel = channels[0] ?? '';
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>New issue</DialogTitle>
          <DialogDescription>Describe the work and choose where it starts.</DialogDescription>
        </DialogHeader>
        {create.error ? <FaultAlert error={create.error} /> : null}
        <DraftForm
          // The first board channel is the default, so start over once the channels arrive.
          key={channel}
          boardId={boardId}
          steps={steps}
          channels={channels}
          initial={emptyDraft(first, channel)}
          submitLabel="Create issue"
          pending={create.isPending}
          onCancel={() => onOpenChange(false)}
          onSubmit={(draft) =>
            create.mutate(requestOf(boardId, { ...draft, stepId: draft.stepId || first }, newId('create-web')))
          }
        />
      </DialogContent>
    </Dialog>
  );
}
