import { create } from '@bufbuild/protobuf';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys, invalidateBoardIssues } from '../query-keys';
import { ruleFromDraft, type LinkDraft, type RuleDraft } from './model';

const slice = (boardId: string) => boardKeys.slice(boardId, 'automation');
const snapshotKey = (boardId: string) => [...slice(boardId), 'snapshot'] as const;

export function useAutomationQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: snapshotKey(boardId),
    queryFn: ({ signal }) => client.getGitHubAutomation({ boardId }, { signal }),
  });
}

export function useSaveRule(boardId: string, current: board.GitHubAutomationRule | undefined) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (draft: RuleDraft) =>
      client.saveGitHubAutomationRule({
        boardId,
        ifRevision: current?.revision ?? 0n,
        rule: create(board.GitHubAutomationRuleSchema, ruleFromDraft(draft, current)),
      }),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: slice(boardId) }),
  });
}

export function useSaveLink(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (draft: LinkDraft) =>
      client.saveGitHubIssueLink({
        boardId,
        issueId: draft.issueId.trim(),
        repositoryId: BigInt(draft.repositoryId.trim()),
        pullNumber: BigInt(draft.pullNumber.trim()),
        ifRevision: 0n,
        role: draft.role,
        confirmed: draft.confirmed,
      }),
    onSuccess: () =>
      Promise.all([
        queryClient.invalidateQueries({ queryKey: slice(boardId) }),
        invalidateBoardIssues(queryClient, boardId),
      ]),
  });
}

export function useRevokeLink(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (link: board.GitHubIssueLink) =>
      client.revokeGitHubIssueLink({
        boardId,
        issueId: link.issueId,
        repositoryId: link.repositoryId,
        pullNumber: link.pullNumber,
        ifRevision: link.revision,
      }),
    onSuccess: () =>
      Promise.all([
        queryClient.invalidateQueries({ queryKey: slice(boardId) }),
        invalidateBoardIssues(queryClient, boardId),
      ]),
  });
}

export function useReevaluate(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (issueId: string | undefined) => client.reevaluateGitHubAutomation({ boardId, issueId }),
    onSuccess: (snapshot) => {
      queryClient.setQueryData(snapshotKey(boardId), snapshot);
      return invalidateBoardIssues(queryClient, boardId);
    },
  });
}
