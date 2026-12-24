import type { board } from '@trogonai/proto';
import { useRef, useState } from 'react';

import { TableSkeleton } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { FieldShell, NativeSelect } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';

import { ArtifactEditor } from './artifact-editor';
import { ArtifactRow } from './artifact-row';
import { useArtifactItem, useArtifactList, useIssueChoices, useMoveArtifact, type ArtifactScope } from './queries';

const wholeNumber = (value: string | undefined) => (value && /^\d+$/.test(value) ? BigInt(value) : undefined);

function Panel({ scope, reveal, revealVersion }: { scope: ArtifactScope; reveal?: bigint; revealVersion?: bigint }) {
  const list = useArtifactList(scope);
  const move = useMoveArtifact(scope);
  const [editing, setEditing] = useState<{ artifact?: board.IssueArtifact } | undefined>();
  const [dragging, setDragging] = useState<bigint>();
  const [dismissed, setDismissed] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);
  const pages = list.data?.pages ?? [];
  const loaded = pages.flatMap((page) => page.artifacts);
  const orderToken = pages.at(-1)?.orderToken ?? '';
  const found = reveal !== undefined && loaded.some((artifact) => artifact.number === reveal);
  const fetched = useArtifactItem(
    { ...scope, number: reveal ?? 0n },
    reveal !== undefined && !dismissed && list.isSuccess && !found,
  );
  const extra = !found && !dismissed && !fetched.isError ? fetched.data : undefined;
  const items = extra ? [extra, ...loaded] : loaded;
  const close = () => {
    setEditing(undefined);
    addButton.current?.focus();
  };
  return (
    <section aria-label="Issue artifacts" className="flex flex-col gap-4">
      <h2 className="text-base font-semibold">Artifacts</h2>
      {list.error ? (
        <FaultAlert error={list.error} title="Could not load artifacts" />
      ) : list.isPending ? (
        <TableSkeleton label="Loading artifacts" />
      ) : items.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">No artifacts yet.</p>
      ) : (
        <ul className="flex flex-col gap-2">
          {items.map((artifact) => (
            <ArtifactRow
              key={String(artifact.number)}
              scope={scope}
              artifact={artifact}
              revealed={artifact.number === reveal && !dismissed}
              revealVersion={revealVersion}
              dragging={dragging}
              onDragChange={setDragging}
              onEdit={(value) => setEditing({ artifact: value })}
              onMove={(number, beforeNumber) => move.mutateAsync({ number, beforeNumber, orderToken })}
              onDeleted={(value) => {
                if (value.number === reveal) setDismissed(true);
                setEditing(undefined);
              }}
            />
          ))}
        </ul>
      )}
      {move.error ? <FaultAlert error={move.error} title="Could not move the artifact" /> : null}
      <div className="flex flex-wrap gap-2">
        {list.hasNextPage ? (
          <Button
            type="button"
            variant="outline"
            disabled={list.isFetchingNextPage}
            onClick={() => void list.fetchNextPage()}
          >
            Load more artifacts
          </Button>
        ) : null}
        <Button ref={addButton} type="button" onClick={() => setEditing({})}>
          Add artifact
        </Button>
      </div>
      {editing ? (
        <ArtifactEditor
          key={editing.artifact ? `${editing.artifact.number}-${editing.artifact.revision}` : 'new'}
          scope={scope}
          artifact={editing.artifact}
          onDone={close}
          onCancel={close}
        />
      ) : null}
    </section>
  );
}

export function ArtifactsScreen({
  boardId,
  issueId,
  artifact,
  version,
  onIssueChange,
}: {
  boardId: string;
  issueId?: string;
  artifact?: string;
  version?: string;
  onIssueChange: (issueId: string | undefined) => void;
}) {
  const issues = useIssueChoices(boardId);
  const choices = issues.data ?? [];
  const options = [
    { value: '', label: 'Select an issue' },
    ...(issueId && !choices.some((issue) => issue.id === issueId) ? [{ value: issueId, label: issueId }] : []),
    ...choices.map((issue) => ({ value: issue.id, label: `#${issue.number} ${issue.title}` })),
  ];
  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Board"
        title="Artifacts"
        description="Plans, notes, links and previews attached to an issue."
      />
      {issues.error ? <FaultAlert error={issues.error} title="Could not load issues" /> : null}
      <FieldShell id="artifact-issue" label="Issue" className="max-w-xl">
        <NativeSelect
          id="artifact-issue"
          value={issueId ?? ''}
          options={options}
          onChange={(value) => onIssueChange(value || undefined)}
        />
      </FieldShell>
      {issueId ? (
        <Panel
          key={issueId}
          scope={{ boardId, issueId }}
          reveal={wholeNumber(artifact)}
          revealVersion={wholeNumber(version)}
        />
      ) : (
        <p className="text-muted-foreground text-[13px]">Select an issue to see its artifacts.</p>
      )}
    </div>
  );
}
