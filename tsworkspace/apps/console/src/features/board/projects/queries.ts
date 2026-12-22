import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

export const projectKeys = {
  list: (boardId: string) => [...boardKeys.slice(boardId, 'projects'), 'list'] as const,
  detail: (boardId: string, projectId: string) =>
    [...boardKeys.slice(boardId, 'projects'), 'detail', projectId] as const,
  workflow: (boardId: string) => [...boardKeys.slice(boardId, 'projects'), 'workflow'] as const,
};

export function useProjectsQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: projectKeys.list(boardId),
    queryFn: async ({ signal }) => (await client.listBoardProjects({ boardId }, { signal })).projects,
  });
}

export function useProjectQuery(boardId: string, projectId: string | undefined) {
  const client = useBoardClient();
  return useQuery({
    queryKey: projectKeys.detail(boardId, projectId ?? ''),
    queryFn: ({ signal }) => client.getBoardProject({ boardId, projectId: projectId! }, { signal }),
    enabled: projectId !== undefined,
  });
}

// Linked issue rows name a workflow step; the page labels them with the step names of this board.
export function useProjectWorkflowSteps(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: projectKeys.workflow(boardId),
    queryFn: async ({ signal }) => (await client.getBoardWorkflow({ boardId }, { signal })).steps,
  });
}

// A refetch that started before the save would land older data over the saved project, so it is cancelled first.
function useStore(boardId: string) {
  const queryClient = useQueryClient();
  return async (project: board.BoardProject) => {
    await Promise.all([
      queryClient.cancelQueries({ queryKey: projectKeys.detail(boardId, project.id) }),
      queryClient.cancelQueries({ queryKey: projectKeys.list(boardId) }),
    ]);
    queryClient.setQueryData(projectKeys.detail(boardId, project.id), project);
    queryClient.setQueryData<board.BoardProject[]>(projectKeys.list(boardId), (projects = []) =>
      projects.some((item) => item.id === project.id)
        ? projects.map((item) => (item.id === project.id ? project : item))
        : [...projects, project],
    );
  };
}

export type ProjectAction = NonNullable<MessageInitShape<typeof board.ChangeBoardProjectRequestSchema>['action']>;

export function useCreateProject(boardId: string) {
  const client = useBoardClient();
  const store = useStore(boardId);
  return useMutation({
    mutationFn: (
      request: Omit<MessageInitShape<typeof board.CreateBoardProjectRequestSchema>, '$typeName' | 'boardId'>,
    ) => client.createBoardProject(create(board.CreateBoardProjectRequestSchema, { ...request, boardId })),
    onSuccess: store,
  });
}

export function useChangeProject(boardId: string) {
  const client = useBoardClient();
  const store = useStore(boardId);
  return useMutation({
    mutationFn: ({ project, action }: { project: board.BoardProject; action: ProjectAction }) =>
      client.changeBoardProject(
        create(board.ChangeBoardProjectRequestSchema, {
          boardId,
          projectId: project.id,
          ifRevision: project.revision,
          action,
        }),
      ),
    onSuccess: store,
  });
}
