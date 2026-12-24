import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys, invalidateBoardIssues } from '../query-keys';
import { isRevisionConflict } from './model';

export const workflowKey = (boardId: string) => [...boardKeys.slice(boardId, 'workflow'), 'steps'] as const;

export function useWorkflowQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: workflowKey(boardId),
    queryFn: ({ signal }) => client.getBoardWorkflow({ boardId }, { signal }),
  });
}

// Every write names the revision it was made against. A revision conflict reloads the workflow so
// the next attempt starts from what the server holds.
function useWorkflowMutation<Input>(boardId: string, send: (input: Input) => Promise<board.BoardWorkflow>) {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: send,
    onSuccess: (workflow) => {
      queryClient.setQueryData(workflowKey(boardId), workflow);
      // Steps decide which column each issue sits in, so the issues slice reloads.
      return invalidateBoardIssues(queryClient, boardId);
    },
    onError: (error) => {
      if (isRevisionConflict(error)) void queryClient.invalidateQueries({ queryKey: workflowKey(boardId) });
    },
  });
}

export function useCreateStep(boardId: string) {
  const client = useBoardClient();
  return useWorkflowMutation(
    boardId,
    (request: Omit<MessageInitShape<typeof board.CreateBoardWorkflowStepRequestSchema>, '$typeName' | 'boardId'>) =>
      client.createBoardWorkflowStep(create(board.CreateBoardWorkflowStepRequestSchema, { ...request, boardId })),
  );
}

export function useUpdateStep(boardId: string) {
  const client = useBoardClient();
  return useWorkflowMutation(
    boardId,
    (request: Omit<MessageInitShape<typeof board.UpdateBoardWorkflowStepRequestSchema>, '$typeName' | 'boardId'>) =>
      client.updateBoardWorkflowStep(create(board.UpdateBoardWorkflowStepRequestSchema, { ...request, boardId })),
  );
}

export function useRetireStep(boardId: string) {
  const client = useBoardClient();
  return useWorkflowMutation(
    boardId,
    (request: Omit<MessageInitShape<typeof board.RetireBoardWorkflowStepRequestSchema>, '$typeName' | 'boardId'>) =>
      client.retireBoardWorkflowStep(create(board.RetireBoardWorkflowStepRequestSchema, { ...request, boardId })),
  );
}
