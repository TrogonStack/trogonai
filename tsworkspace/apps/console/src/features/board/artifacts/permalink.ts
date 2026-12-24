export function permalink(
  scope: { boardId: string; issueId: string },
  artifactNumber: bigint,
  revision?: bigint,
  origin: string = window.location.origin,
): string {
  const url = new URL(`/boards/${encodeURIComponent(scope.boardId)}/artifacts`, origin);
  url.searchParams.set('issue', scope.issueId);
  url.searchParams.set('artifact', String(artifactNumber));
  if (revision !== undefined) url.searchParams.set('version', String(revision));
  return url.href;
}
