const text = (value: unknown) => {
  if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  return typeof value === 'string' && value !== '' ? value : undefined;
};

export type LegacyBoardDestination =
  | { to: '/boards' }
  | { to: '/boards/$boardId/issues'; params: { boardId: string } }
  | {
      to: '/boards/$boardId/issues/$issueId';
      params: { boardId: string; issueId: string };
      search: { comment?: string };
    }
  | {
      to: '/boards/$boardId/artifacts';
      params: { boardId: string };
      search: { issue: string; artifact: string; version?: string };
    };

/**
 * Maps the Board page's query (`board`, `issue`, `artifact`, `version`, `comment`) to the Console
 * route that shows the same thing. The issue route then resolves where the issue lives now.
 */
export function legacyBoardDestination(search: Record<string, unknown>): LegacyBoardDestination {
  const boardId = text(search.board);
  if (!boardId) return { to: '/boards' };
  const issueId = text(search.issue);
  if (!issueId) return { to: '/boards/$boardId/issues', params: { boardId } };
  const artifact = text(search.artifact);
  if (artifact) {
    const version = text(search.version);
    return {
      to: '/boards/$boardId/artifacts',
      params: { boardId },
      search: { issue: issueId, artifact, ...(version ? { version } : {}) },
    };
  }
  const comment = text(search.comment);
  return {
    to: '/boards/$boardId/issues/$issueId',
    params: { boardId, issueId },
    search: comment ? { comment } : {},
  };
}
