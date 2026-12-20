import { useForm } from '@tanstack/react-form';
import type { board } from '@trogonai/proto';
import { ChevronRightIcon, Trash2Icon } from 'lucide-react';
import { useRef, useState } from 'react';
import { z } from 'zod';

import { ConfirmDialog } from '@/components/confirm-dialog';
import { FaultAlert } from '@/components/fault-alert';
import { TextField, firstMessage } from '@/components/field';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';

import { permalink } from './permalink';
import { ArtifactPreview } from './preview';
import { artifactKindLabels, useDeleteArtifact, type ArtifactScope } from './queries';
import { VersionHistory } from './version-history';

const moveSchema = z.object({
  before: z
    .string()
    .trim()
    .refine((value) => value === '' || (/^\d+$/.test(value) && BigInt(value) > 0n), 'Enter a positive artifact number'),
});

function MoveForm({ onMove }: { onMove: (before: bigint | undefined) => Promise<unknown> }) {
  const form = useForm({
    defaultValues: { before: '' },
    validators: { onSubmit: moveSchema },
    onSubmit: async ({ value }) => {
      const before = value.before.trim();
      await onMove(before === '' ? undefined : BigInt(before)).catch(() => undefined);
    },
  });
  return (
    <form
      className="flex flex-wrap items-end gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void form.handleSubmit();
      }}
    >
      <form.Field name="before">
        {(field) => (
          <TextField
            id="move-before"
            label="Move before artifact number"
            type="number"
            placeholder="End of list"
            value={field.state.value}
            onChange={field.handleChange}
            onBlur={field.handleBlur}
            error={firstMessage(field.state.meta.errors)}
            className="w-56"
          />
        )}
      </form.Field>
      <Button type="submit" variant="outline">
        Move artifact
      </Button>
    </form>
  );
}

export function ArtifactRow({
  scope,
  artifact,
  revealed,
  revealVersion,
  dragging,
  onDragChange,
  onEdit,
  onMove,
  onDeleted,
}: {
  scope: ArtifactScope;
  artifact: board.IssueArtifact;
  revealed: boolean;
  revealVersion?: bigint;
  dragging: bigint | undefined;
  onDragChange: (number: bigint | undefined) => void;
  onEdit: (artifact: board.IssueArtifact) => void;
  onMove: (number: bigint, before: bigint | undefined) => Promise<unknown>;
  onDeleted: (artifact: board.IssueArtifact) => void;
}) {
  const [open, setOpen] = useState(revealed);
  const [confirming, setConfirming] = useState(false);
  const remove = useDeleteArtifact(scope);
  const deleteKey = useRef(crypto.randomUUID());
  const artifactRef = { ...scope, number: artifact.number };
  const title = `${artifact.name} · ${artifactKindLabels[artifact.kind]}`;
  return (
    <li
      className="border-border bg-card rounded-lg border"
      onDragOver={(event) => {
        if (dragging !== undefined) event.preventDefault();
      }}
      onDrop={(event) => {
        if (dragging === undefined) return;
        event.preventDefault();
        const number = dragging;
        onDragChange(undefined);
        if (number !== artifact.number) void onMove(number, artifact.number).catch(() => undefined);
      }}
    >
      <button
        type="button"
        draggable
        aria-expanded={open}
        className="hover:bg-foreground/5 flex w-full items-center gap-2 px-3 py-2.5 text-left text-[13px] font-medium"
        onClick={() => setOpen((value) => !value)}
        onDragStart={(event) => {
          onDragChange(artifact.number);
          event.dataTransfer.setData('text/plain', String(artifact.number));
        }}
        onDragEnd={() => onDragChange(undefined)}
      >
        <ChevronRightIcon className={cn('size-3.5 transition-transform', open && 'rotate-90')} aria-hidden="true" />
        {title}
      </button>
      {open ? (
        <div className="border-border flex flex-col gap-3 border-t p-3">
          <p className="text-muted-foreground text-xs">{`Artifact #${artifact.number}`}</p>
          <ArtifactPreview artifact={artifact} artifactRef={artifactRef} />
          <div className="flex flex-wrap items-center gap-2">
            <Button type="button" variant="outline" size="sm" onClick={() => onEdit(artifact)}>
              Edit
            </Button>
            <Button type="button" variant="destructive" size="sm" onClick={() => setConfirming(true)}>
              Delete
            </Button>
            <a className="text-primary-ink text-[13px] underline" href={permalink(scope, artifact.number)}>
              Permalink
            </a>
          </div>
          {remove.error ? <FaultAlert error={remove.error} title="Could not delete the artifact" /> : null}
          <VersionHistory
            artifactRef={artifactRef}
            artifact={artifact}
            revealVersion={revealed ? revealVersion : undefined}
          />
          <MoveForm onMove={(before) => onMove(artifact.number, before)} />
          <ConfirmDialog
            open={confirming}
            onOpenChange={setConfirming}
            icon={<Trash2Icon className="size-5" aria-hidden="true" />}
            title="Delete this artifact?"
            description="The artifact and its versions are removed from the issue."
            confirmLabel="Delete artifact"
            onConfirm={() => {
              setConfirming(false);
              remove.mutate({ artifact, idempotencyKey: deleteKey.current }, { onSuccess: () => onDeleted(artifact) });
            }}
          />
        </div>
      ) : null}
    </li>
  );
}
