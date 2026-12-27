import { create } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useState } from 'react';

import { NativeSelect } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';

import { useBoardClient } from '../context';
import { messageOf, newId } from './model';
import { issueKeys, useMetadataQuery } from './queries';

type Kind = 'label' | 'milestone';

const kindOf = (entry: board.IssueMetadata): Kind | undefined =>
  entry.definition.case === 'label' ? 'label' : entry.definition.case === 'milestone' ? 'milestone' : undefined;

/** Entries of this kind that can still be chosen; a closed milestone cannot. */
const choosable = (entries: readonly board.IssueMetadata[], kind: Kind) =>
  entries.filter(
    (entry) => kindOf(entry) === kind && !(entry.definition.case === 'milestone' && entry.definition.value.closed),
  );

// Board stores a label color as six hex digits with no leading '#'.
export const defaultLabelColor = '6b7280';

// Board refuses an entry whose id differs from the request's resource id.
function entryFor(kind: Kind, id: string, name: string): board.IssueMetadata {
  return create(board.IssueMetadataSchema, {
    id,
    name,
    definition:
      kind === 'label'
        ? { case: 'label', value: { color: defaultLabelColor } }
        : { case: 'milestone', value: { closed: false } },
  });
}

/**
 * Choose an existing label or milestone, or create one; a clash on create reuses the existing match.
 * The picker is left out when the catalog cannot be read, and says why unless reading it is denied.
 */
export function MetadataPicker({
  boardId,
  kind,
  onChoose,
}: {
  boardId: string;
  kind: Kind;
  onChoose: (name: string) => void;
}) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const metadata = useMetadataQuery(boardId);
  const [name, setName] = useState('');
  const [existing, setExisting] = useState('');
  const [message, setMessage] = useState<string>();
  const [saving, setSaving] = useState(false);
  const available = choosable(metadata.data ?? [], kind);

  if (metadata.isError) {
    if (ConnectError.from(metadata.error).code === Code.PermissionDenied) return null;
    return (
      <p role="alert" className="text-danger-ink text-xs">
        {messageOf(metadata.error)}
      </p>
    );
  }

  const create_ = async () => {
    const wanted = name.trim();
    if (!wanted) return;
    setMessage(undefined);
    const find = (entries: readonly board.IssueMetadata[]) =>
      choosable(entries, kind).find((entry) => entry.name.toLowerCase() === wanted.toLowerCase());
    const match = find(available);
    if (match) {
      onChoose(match.name);
      setName('');
      return;
    }
    setSaving(true);
    try {
      const id = newId(kind);
      const saved = await client.saveIssueMetadata({ boardId, id, ifRevision: 0n, entry: entryFor(kind, id, wanted) });
      await queryClient.invalidateQueries({ queryKey: issueKeys.metadata(boardId) });
      onChoose(saved.name);
      setName('');
    } catch (error) {
      const code = ConnectError.from(error).code;
      if (code === Code.InvalidArgument || code === Code.AlreadyExists || code === Code.Aborted) {
        const fresh = await client.listIssueMetadata({ boardId });
        const found = find(fresh.entries);
        if (found) {
          await queryClient.invalidateQueries({ queryKey: issueKeys.metadata(boardId) });
          onChoose(found.name);
          setName('');
          return;
        }
      }
      setMessage(code === Code.PermissionDenied ? `You cannot create a ${kind} here.` : messageOf(error));
    } finally {
      setSaving(false);
    }
  };

  return (
    <details>
      <summary className="cursor-pointer text-[13px]">Choose or create labels and milestones</summary>
      <div className="mt-2 flex flex-wrap items-end gap-2">
        <NativeSelect
          label={`Existing ${kind}`}
          className="w-44"
          value={existing}
          options={[
            { value: '', label: `Existing ${kind}` },
            ...available.map((entry) => ({ value: entry.name, label: entry.name })),
          ]}
          onChange={(value) => {
            setExisting(value);
            if (value) onChoose(value);
            setExisting('');
          }}
        />
        <Input
          aria-label={`New ${kind} name`}
          className="h-8 w-44"
          value={name}
          maxLength={256}
          onChange={(event) => setName(event.target.value)}
        />
        <Button type="button" variant="outline" disabled={saving} onClick={() => void create_()}>
          Create {kind}
        </Button>
      </div>
      {message ? (
        <p role="alert" className="text-danger-ink text-xs">
          {message}
        </p>
      ) : null}
    </details>
  );
}
