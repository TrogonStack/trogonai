import { useMutation } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { FaultAlert } from '@/components/fault-alert';
import { Button } from '@/components/ui/button';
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
  const channelsQuery = useBoardChannelsQuery(boardId);
  const channels = channelsQuery.data ?? [];
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>New issue</DialogTitle>
          <DialogDescription>Describe the work and choose where it starts.</DialogDescription>
        </DialogHeader>
        {create.error ? <FaultAlert error={create.error} /> : null}
        {channelsQuery.isPending ? (
          // The first board channel is the default, so the form waits for the channels instead of
          // starting over when they arrive and dropping what was already typed.
          <p role="status" className="text-muted-foreground text-sm">
            Loading channels…
          </p>
        ) : channelsQuery.isError && channelsQuery.data === undefined ? (
          // Without the board channels the form would offer none and default to an empty channel.
          <div className="flex flex-col items-start gap-3">
            <FaultAlert error={channelsQuery.error} title="The board channels could not be loaded" />
            <Button type="button" variant="outline" size="sm" onClick={() => void channelsQuery.refetch()}>
              Retry
            </Button>
          </div>
        ) : (
          <>
            {channelsQuery.isRefetchError ? (
              <div className="flex flex-col items-start gap-3">
                <FaultAlert error={channelsQuery.error} title="The board channels could not be refreshed" />
                <Button type="button" variant="outline" size="sm" onClick={() => void channelsQuery.refetch()}>
                  Retry
                </Button>
              </div>
            ) : null}
            <DraftForm
              boardId={boardId}
              steps={steps}
              channels={channels}
              initial={emptyDraft(first, channels[0] ?? '')}
              submitLabel="Create issue"
              pending={create.isPending}
              onCancel={() => onOpenChange(false)}
              onSubmit={(draft) =>
                create.mutate(requestOf(boardId, { ...draft, stepId: draft.stepId || first }, newId('create-web')))
              }
            />
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
